import { lstatSync, readlinkSync, realpathSync } from "node:fs";
import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";

const WORKTREE_ROOTS_RAW: unknown = JSON.parse("LUNE_WORKTREE_ROOTS");
const POLICY_RAW: unknown = JSON.parse("LUNE_REVIEW_GUARD_POLICY");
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

type GuardDecision =
  | { readonly kind: "allow" }
  | { readonly kind: "block"; readonly reason: string };

type PiToolCall =
  | { readonly kind: "readonly_tool" }
  | { readonly kind: "write"; readonly path: string }
  | { readonly kind: "bash"; readonly command: string }
  | { readonly kind: "denied"; readonly reason: string };

type PiExtensionApi = {
  on(
    event: "tool_call",
    handler: (event: unknown) => Promise<BlockDecision | undefined>,
  ): void;
};

type ShellToken =
  | { readonly kind: "word"; readonly value: string }
  | { readonly kind: "sep"; readonly value: string }
  | { readonly kind: "redir"; readonly value: string }
  | { readonly kind: "redir_dup"; readonly value: string };

type ShellSegment = {
  readonly words: readonly string[];
  readonly redirTargets: readonly string[];
};

type TokenizeResult =
  | { readonly ok: true; readonly tokens: readonly ShellToken[]; readonly nested: readonly string[] }
  | { readonly ok: false; readonly error: string };

type SegmentSplitResult =
  | { readonly ok: true; readonly segments: readonly ShellSegment[] }
  | { readonly ok: false; readonly error: string };

type UnwrappedSegment =
  | { readonly ok: true; readonly words: readonly string[]; readonly changedDir: boolean }
  | { readonly ok: false; readonly error: string };

type ResolvedPath =
  | { readonly ok: true; readonly path: string }
  | { readonly ok: false };

type ReviewGuardPolicy = {
  readonly gitReadonlySubcommands: ReadonlySet<string>;
  readonly gitSafeGlobalBareFlags: ReadonlySet<string>;
  readonly gitSafeGlobalValueFlags: ReadonlySet<string>;
  readonly gitSafeConfigExact: ReadonlySet<string>;
  readonly gitSafeConfigPrefixes: readonly string[];
  readonly gitBranchReadonlyBareFlags: ReadonlySet<string>;
  readonly gitBranchReadonlyValueFlags: ReadonlySet<string>;
  readonly gitBranchReadonlyInlineValueFlags: ReadonlySet<string>;
  readonly gitConfigReadonlyActionFlags: ReadonlySet<string>;
  readonly gitConfigReadonlySubcommands: ReadonlySet<string>;
  readonly gitConfigReadonlyBareFlags: ReadonlySet<string>;
  readonly gitConfigReadonlyValueFlags: ReadonlySet<string>;
  readonly gitDangerousEnvVars: ReadonlySet<string>;
  readonly gitDangerousEnvPrefixes: readonly string[];
  readonly gitHashObjectReadonlyBareFlags: ReadonlySet<string>;
  readonly gitHashObjectReadonlyValueFlags: ReadonlySet<string>;
  readonly ghReadonlySubcommands: Readonly<Record<string, ReadonlySet<string>>>;
  readonly ghApiReadonlyBoolFlags: ReadonlySet<string>;
  readonly ghApiReadonlyValueFlags: ReadonlySet<string>;
  readonly shellReadonlyCommands: ReadonlySet<string>;
};

const ALLOW: GuardDecision = { kind: "allow" };

function block(reason: string): GuardDecision {
  return { kind: "block", reason };
}

function assertNever(value: never): never {
  throw new Error(`unhandled variant: ${String(value)}`);
}

function invariant(condition: boolean, message: string): asserts condition {
  if (!condition) {
    throw new Error(message);
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function parseNonEmptyStringArray(raw: unknown, label: string): readonly string[] {
  invariant(Array.isArray(raw), `${label} must be an array`);
  invariant(raw.length > 0, `${label} must not be empty`);
  const items: string[] = [];
  for (const item of raw) {
    invariant(typeof item === "string" && item.length > 0, `${label} entry must be a non-empty string`);
    items.push(item);
  }
  return items;
}

function parseStringSet(record: Record<string, unknown>, key: string): ReadonlySet<string> {
  return new Set(parseNonEmptyStringArray(record[key], key));
}

function parseGhReadonlyMap(
  record: Record<string, unknown>,
  key: string,
): Readonly<Record<string, ReadonlySet<string>>> {
  const raw = record[key];
  invariant(isRecord(raw), `${key} must be an object`);
  const entries = Object.entries(raw);
  invariant(entries.length > 0, `${key} must not be empty`);
  const result: Record<string, ReadonlySet<string>> = {};
  for (const [command, subcommands] of entries) {
    invariant(command.length > 0, `${key} key must not be empty`);
    result[command] = new Set(parseNonEmptyStringArray(subcommands, `${key}.${command}`));
  }
  return result;
}

function parsePolicy(raw: unknown): ReviewGuardPolicy {
  invariant(isRecord(raw), "review guard policy must be an object");
  const prefixes = parseNonEmptyStringArray(raw["gitSafeConfigPrefixes"], "gitSafeConfigPrefixes");
  for (const prefix of prefixes) {
    invariant(prefix.endsWith("."), "gitSafeConfigPrefixes entries must end with '.'");
  }
  const dangerousEnvPrefixes = parseNonEmptyStringArray(
    raw["gitDangerousEnvPrefixes"],
    "gitDangerousEnvPrefixes",
  );
  return {
    gitReadonlySubcommands: parseStringSet(raw, "gitReadonlySubcommands"),
    gitSafeGlobalBareFlags: parseStringSet(raw, "gitSafeGlobalBareFlags"),
    gitSafeGlobalValueFlags: parseStringSet(raw, "gitSafeGlobalValueFlags"),
    gitSafeConfigExact: parseStringSet(raw, "gitSafeConfigExact"),
    gitSafeConfigPrefixes: prefixes,
    gitBranchReadonlyBareFlags: parseStringSet(raw, "gitBranchReadonlyBareFlags"),
    gitBranchReadonlyValueFlags: parseStringSet(raw, "gitBranchReadonlyValueFlags"),
    gitBranchReadonlyInlineValueFlags: parseStringSet(raw, "gitBranchReadonlyInlineValueFlags"),
    gitConfigReadonlyActionFlags: parseStringSet(raw, "gitConfigReadonlyActionFlags"),
    gitConfigReadonlySubcommands: parseStringSet(raw, "gitConfigReadonlySubcommands"),
    gitConfigReadonlyBareFlags: parseStringSet(raw, "gitConfigReadonlyBareFlags"),
    gitConfigReadonlyValueFlags: parseStringSet(raw, "gitConfigReadonlyValueFlags"),
    gitDangerousEnvVars: parseStringSet(raw, "gitDangerousEnvVars"),
    gitDangerousEnvPrefixes: dangerousEnvPrefixes,
    gitHashObjectReadonlyBareFlags: parseStringSet(raw, "gitHashObjectReadonlyBareFlags"),
    gitHashObjectReadonlyValueFlags: parseStringSet(raw, "gitHashObjectReadonlyValueFlags"),
    ghReadonlySubcommands: parseGhReadonlyMap(raw, "ghReadonlySubcommands"),
    ghApiReadonlyBoolFlags: parseStringSet(raw, "ghApiReadonlyBoolFlags"),
    ghApiReadonlyValueFlags: parseStringSet(raw, "ghApiReadonlyValueFlags"),
    shellReadonlyCommands: parseStringSet(raw, "shellReadonlyCommands"),
  };
}

const SHELL_PREFIX_KEYWORDS = new Set<string>([
  "!",
  "{",
  "}",
  "if",
  "then",
  "elif",
  "else",
  "do",
  "while",
  "until",
  "coproc",
]);

const READONLY_PI_TOOLS = new Set<string>(["read", "grep", "find", "ls"]);

const TRANSPARENT_WRAPPERS = new Set<string>([
  "builtin",
  "command",
  "env",
  "exec",
  "nice",
  "nohup",
  "time",
  "timeout",
]);

const DIR_CHANGING_COMMANDS = new Set<string>(["cd", "pushd", "popd"]);

function isNotFoundError(error: unknown): boolean {
  if (!isRecord(error)) {
    return false;
  }
  const code = error["code"];
  return code === "ENOENT" || code === "ENOTDIR";
}

function resolveCanonicalRoots(raw: unknown): readonly string[] {
  const rawRoots = parseNonEmptyStringArray(raw, "worktreeRoots");
  invariant(rawRoots.length <= WORKTREE_ROOTS_MAX, "worktree roots exceed limit");
  const roots = new Set<string>();
  for (const item of rawRoots) {
    const absolutePath = resolve(item);
    invariant(absolutePath !== sep, "worktree root cannot be filesystem root");
    roots.add(absolutePath);
    try {
      const canonical = realpathSync(absolutePath);
      invariant(canonical !== sep, "canonical worktree root cannot be filesystem root");
      roots.add(canonical);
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

const POLICY: ReviewGuardPolicy = parsePolicy(POLICY_RAW);
const CANONICAL_WORKTREE_ROOTS: readonly string[] = resolveCanonicalRoots(WORKTREE_ROOTS_RAW);

function pushPathComponents(stack: string[], rawPath: string): boolean {
  const parts = rawPath.split(sep);
  for (let index = parts.length - 1; index >= 0; index -= 1) {
    const part = parts[index];
    if (part === undefined || part.length === 0 || part === ".") {
      continue;
    }
    if (stack.length >= PATH_COMPONENTS_MAX) {
      return false;
    }
    stack.push(part);
  }
  return true;
}

function resolveWithExistingAncestor(targetPath: string, cwd: string): ResolvedPath {
  invariant(targetPath.length > 0, "target path must not be empty");
  invariant(cwd.length > 0, "cwd must not be empty");
  let current = sep;
  const pending: string[] = [];
  if (!pushPathComponents(pending, targetPath)) {
    return { ok: false };
  }
  if (!isAbsolute(targetPath)) {
    if (!pushPathComponents(pending, isAbsolute(cwd) ? cwd : resolve(cwd))) {
      return { ok: false };
    }
  }
  let symlinkHops = 0;

  for (let step = 0; step < PATH_RESOLUTION_STEPS_MAX; step += 1) {
    const component = pending.pop();
    if (component === undefined) {
      return { ok: true, path: current };
    }
    if (component === "..") {
      current = dirname(current);
      continue;
    }
    const candidate = join(current, component);
    let stat;
    try {
      stat = lstatSync(candidate);
    } catch (error) {
      if (isNotFoundError(error)) {
        current = candidate;
        continue;
      }
      return { ok: false };
    }
    if (stat.isSymbolicLink()) {
      symlinkHops += 1;
      if (symlinkHops > SYMLINK_HOPS_MAX) {
        return { ok: false };
      }
      let linkTarget: string;
      try {
        linkTarget = readlinkSync(candidate);
      } catch {
        return { ok: false };
      }
      if (isAbsolute(linkTarget)) {
        current = sep;
      }
      if (!pushPathComponents(pending, linkTarget)) {
        return { ok: false };
      }
      continue;
    }
    current = candidate;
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

function hasDynamicShellPath(target: string): boolean {
  return target.startsWith("~") || /[$`*?\[\]{}]/.test(target);
}

function isDangerousEnvName(name: string): boolean {
  return (
    POLICY.gitDangerousEnvVars.has(name) ||
    POLICY.gitDangerousEnvPrefixes.some((prefix) => name.startsWith(prefix))
  );
}

function checkShellWriteTarget(
  target: string,
  cwd: string,
  roots: readonly string[],
  cwdDirty: boolean,
  description: string,
): GuardDecision {
  if (target === "/dev/null") {
    return ALLOW;
  }
  if (hasDynamicShellPath(target)) {
    return block(`review-only step: dynamic shell target (${target}) is not allowed`);
  }
  if (cwdDirty && !isAbsolute(target)) {
    return block(
      `review-only step: relative target (${target}) after directory change is not allowed`,
    );
  }
  if (isInsideWorktree(target, cwd, roots)) {
    return block(description);
  }
  return ALLOW;
}

function isSafeGitConfig(spec: string): boolean {
  const equalsIndex = spec.indexOf("=");
  const key = (equalsIndex >= 0 ? spec.slice(0, equalsIndex) : spec).trim().toLowerCase();
  if (key.length === 0) {
    return false;
  }
  return (
    POLICY.gitSafeConfigExact.has(key) ||
    POLICY.gitSafeConfigPrefixes.some((prefix) => key.startsWith(prefix))
  );
}

function isReadonlyHttpMethod(method: string): boolean {
  const upper = method.toUpperCase();
  return upper === "GET" || upper === "HEAD";
}

function isInlineValueFlag(token: string, allowed: ReadonlySet<string>): boolean {
  const eq = token.indexOf("=");
  if (eq <= 0) {
    return false;
  }
  return allowed.has(token.slice(0, eq));
}

function isInlineBoolFlag(token: string, allowed: ReadonlySet<string>): boolean {
  const eq = token.indexOf("=");
  if (eq <= 0) {
    return false;
  }
  const flag = token.slice(0, eq);
  const value = token.slice(eq + 1);
  return allowed.has(flag) && (value === "true" || value === "false");
}

function isGraphqlEndpoint(token: string): boolean {
  const queryIndex = token.indexOf("?");
  const withoutQuery = queryIndex >= 0 ? token.slice(0, queryIndex) : token;
  const hashIndex = withoutQuery.indexOf("#");
  const withoutFragment = hashIndex >= 0 ? withoutQuery.slice(0, hashIndex) : withoutQuery;
  const normalized = withoutFragment.replace(/^\/+|\/+$/g, "").toLowerCase();
  return normalized === "graphql" || normalized.endsWith("/graphql");
}

function checkGitBranchArgs(rest: readonly string[]): GuardDecision {
  invariant(rest.length <= TOKENS_MAX, "git branch args exceed token limit");
  let explicitList = false;
  let positionalCount = 0;
  let afterDoubleDash = false;
  let argIndex = 0;
  while (argIndex < rest.length) {
    const prevIndex = argIndex;
    const token = rest[argIndex];
    if (token === undefined) break;
    if (!afterDoubleDash && token === "--") {
      afterDoubleDash = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    if (afterDoubleDash || !token.startsWith("-")) {
      positionalCount += 1;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    if (token === "-l" || token === "--list") {
      explicitList = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    if (POLICY.gitBranchReadonlyValueFlags.has(token)) {
      argIndex += 1;
      const nextToken = rest[argIndex];
      if (nextToken !== undefined && !nextToken.startsWith("-")) {
        argIndex += 1;
      }
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    if (
      isInlineValueFlag(token, POLICY.gitBranchReadonlyValueFlags) ||
      isInlineValueFlag(token, POLICY.gitBranchReadonlyInlineValueFlags) ||
      POLICY.gitBranchReadonlyBareFlags.has(token)
    ) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git branch parser must advance");
      continue;
    }
    return block(`review-only step: git branch ${token} is not allowed`);
  }
  invariant(positionalCount <= rest.length, "positional count cannot exceed args length");
  if (positionalCount > 0 && !explicitList) {
    return block("review-only step: creating a git branch is not allowed");
  }
  return ALLOW;
}

function checkGitTagArgs(rest: readonly string[]): GuardDecision {
  invariant(rest.length <= TOKENS_MAX, "git tag args exceed token limit");
  if (rest.length === 0) {
    return ALLOW;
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
      return block(`review-only step: git tag ${token} is not allowed`);
    }
  }
  if (hasReadFlag) {
    return ALLOW;
  }
  return block("review-only step: creating a git tag is not allowed");
}

function checkGitRemoteArgs(rest: readonly string[]): GuardDecision {
  invariant(rest.length <= TOKENS_MAX, "git remote args exceed token limit");
  let index = 0;
  if (rest[0] === "-v" || rest[0] === "--verbose") {
    index = 1;
  }
  const subcommand = rest[index];
  if (subcommand === undefined || subcommand === "show" || subcommand === "get-url") {
    return ALLOW;
  }
  return block(`review-only step: git remote ${subcommand} is not allowed`);
}

function checkGitConfigArgs(rest: readonly string[]): GuardDecision {
  invariant(rest.length <= TOKENS_MAX, "git config args exceed token limit");
  let hasRead = false;
  let listMode = false;
  let positionalCount = 0;
  let afterDoubleDash = false;
  let argIndex = 0;

  const first = rest[0];
  if (first !== undefined && POLICY.gitConfigReadonlySubcommands.has(first)) {
    hasRead = true;
    listMode = first === "list";
    argIndex = 1;
  }

  while (argIndex < rest.length) {
    const prevIndex = argIndex;
    const token = rest[argIndex];
    if (token === undefined) break;
    if (!afterDoubleDash && token === "--") {
      afterDoubleDash = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git config parser must advance");
      continue;
    }
    if (afterDoubleDash || !token.startsWith("-")) {
      if (!hasRead) {
        return block("review-only step: modifying git config is not allowed");
      }
      positionalCount += 1;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git config parser must advance");
      continue;
    }
    if (POLICY.gitConfigReadonlyActionFlags.has(token)) {
      hasRead = true;
      if (token === "-l" || token === "--list") {
        listMode = true;
      }
      argIndex += 1;
      invariant(argIndex > prevIndex, "git config parser must advance");
      continue;
    }
    if (POLICY.gitConfigReadonlyValueFlags.has(token)) {
      if (rest[argIndex + 1] === undefined) {
        return block(`review-only step: malformed git config ${token} option`);
      }
      argIndex += 2;
      invariant(argIndex > prevIndex, "git config parser must advance");
      continue;
    }
    if (
      isInlineValueFlag(token, POLICY.gitConfigReadonlyValueFlags) ||
      POLICY.gitConfigReadonlyBareFlags.has(token)
    ) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git config parser must advance");
      continue;
    }
    return block(`review-only step: git config ${token} is not allowed`);
  }
  invariant(positionalCount <= rest.length, "positional count cannot exceed args length");
  if (!hasRead) {
    return block("review-only step: modifying git config is not allowed");
  }
  if (listMode && positionalCount > 0) {
    return block("review-only step: git config list does not accept positional arguments");
  }
  return ALLOW;
}

function checkGitHashObjectArgs(rest: readonly string[]): GuardDecision {
  invariant(rest.length <= TOKENS_MAX, "git hash-object args exceed token limit");
  let afterDoubleDash = false;
  let argIndex = 0;
  while (argIndex < rest.length) {
    const prevIndex = argIndex;
    const token = rest[argIndex];
    if (token === undefined) break;
    if (!afterDoubleDash && token === "--") {
      afterDoubleDash = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git hash-object parser must advance");
      continue;
    }
    if (afterDoubleDash || !token.startsWith("-")) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git hash-object parser must advance");
      continue;
    }
    if (POLICY.gitHashObjectReadonlyValueFlags.has(token)) {
      if (rest[argIndex + 1] === undefined) {
        return block(`review-only step: malformed git hash-object ${token} option`);
      }
      argIndex += 2;
      invariant(argIndex > prevIndex, "git hash-object parser must advance");
      continue;
    }
    if (
      isInlineValueFlag(token, POLICY.gitHashObjectReadonlyValueFlags) ||
      POLICY.gitHashObjectReadonlyBareFlags.has(token)
    ) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git hash-object parser must advance");
      continue;
    }
    return block(`review-only step: git hash-object ${token} is not allowed`);
  }
  return ALLOW;
}

function checkGitReadonlyArgs(subcommand: string, rest: readonly string[]): GuardDecision {
  invariant(subcommand.length > 0, "git subcommand must not be empty");
  invariant(rest.length <= TOKENS_MAX, "git args exceed token limit");
  let afterDoubleDash = false;
  let argIndex = 0;
  while (argIndex < rest.length) {
    const prevIndex = argIndex;
    const token = rest[argIndex];
    if (token === undefined) break;
    if (!afterDoubleDash && token === "--") {
      afterDoubleDash = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "git readonly arg parser must advance");
      continue;
    }
    if (!afterDoubleDash) {
      if (token === "--output" || token.startsWith("--output=")) {
        return block(`review-only step: git ${subcommand} --output is not allowed`);
      }
      if (token === "--ext-diff") {
        return block(`review-only step: git ${subcommand} --ext-diff is not allowed`);
      }
      if (subcommand === "grep") {
        if (token === "-e") {
          if (rest[argIndex + 1] === undefined) {
            return block("review-only step: malformed git grep -e option");
          }
          argIndex += 2;
          invariant(argIndex > prevIndex, "git readonly arg parser must advance");
          continue;
        }
        if (
          token.startsWith("--open-") ||
          (token.startsWith("-") && !token.startsWith("--") && token.slice(1).includes("O"))
        ) {
          return block(`review-only step: git grep ${token} is not allowed`);
        }
      }
      if (
        subcommand === "ls-remote" &&
        (token.startsWith("--upload-") ||
          token === "--exec" ||
          token.startsWith("--exec=") ||
          (token.startsWith("-") && !token.startsWith("--") && token.slice(1).includes("u")))
      ) {
        return block(`review-only step: git ls-remote ${token} is not allowed`);
      }
    }
    argIndex += 1;
    invariant(argIndex > prevIndex, "git readonly arg parser must advance");
  }
  return ALLOW;
}

function checkGitArgs(args: readonly string[]): GuardDecision {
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
      return ALLOW;
    }
    if (arg === "-c" || arg === "--config-env") {
      const value = args[argIndex + 1];
      if (value === undefined) {
        return block(`review-only step: malformed git ${arg} option`);
      }
      if (!isSafeGitConfig(value)) {
        return block(`review-only step: git ${arg} ${value} is not allowed`);
      }
      argIndex += 2;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("--config-env=")) {
      if (!isSafeGitConfig(arg.slice("--config-env=".length))) {
        return block(`review-only step: git ${arg} is not allowed`);
      }
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("-c") && arg.length > 2) {
      if (!isSafeGitConfig(arg.slice(2))) {
        return block(`review-only step: git ${arg} is not allowed`);
      }
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (POLICY.gitSafeGlobalValueFlags.has(arg)) {
      if (args[argIndex + 1] === undefined) {
        return block(`review-only step: malformed git ${arg} option`);
      }
      argIndex += 2;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (isInlineValueFlag(arg, POLICY.gitSafeGlobalValueFlags)) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("-C") && arg.length > 2) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (POLICY.gitSafeGlobalBareFlags.has(arg)) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "git global flag parser must advance");
      continue;
    }
    if (arg.startsWith("-")) {
      return block(`review-only step: git global flag ${arg} is not allowed`);
    }
    break;
  }
  const subcommand = args[argIndex];
  if (subcommand === undefined) {
    return ALLOW;
  }
  const rest = args.slice(argIndex + 1);
  invariant(rest.length < args.length, "git rest slice must be strictly shorter than args");

  if (POLICY.gitReadonlySubcommands.has(subcommand)) {
    return checkGitReadonlyArgs(subcommand, rest);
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
      if (rest[0] === "list" || rest[0] === "show") {
        return checkGitReadonlyArgs("stash", rest);
      }
      return block("review-only step: modifying git stash is not allowed");
    case "worktree":
      if (rest[0] === "list") return ALLOW;
      return block("review-only step: modifying git worktrees is not allowed");
    case "reflog":
      if (rest.length === 0 || rest[0] === "show" || rest[0] === "exists") {
        return checkGitReadonlyArgs("reflog", rest);
      }
      return block("review-only step: modifying git reflog is not allowed");
    case "submodule":
      if (rest.length === 0 || rest[0] === "status" || rest[0] === "summary") return ALLOW;
      return block("review-only step: modifying git submodules is not allowed");
    case "hash-object":
      return checkGitHashObjectArgs(rest);
    default:
      return block(`review-only step: git ${subcommand} is not allowed`);
  }
}

function checkGhApiArgs(args: readonly string[]): GuardDecision {
  invariant(args.length <= TOKENS_MAX, "gh api args exceed token limit");
  let afterDoubleDash = false;
  let argIndex = 0;
  while (argIndex < args.length) {
    const prevIndex = argIndex;
    const token = args[argIndex];
    if (token === undefined) break;
    if (!afterDoubleDash && token === "--") {
      afterDoubleDash = true;
      argIndex += 1;
      invariant(argIndex > prevIndex, "gh api parser must advance");
      continue;
    }
    if (afterDoubleDash || !token.startsWith("-")) {
      if (isGraphqlEndpoint(token)) {
        return block("review-only step: gh api graphql is not allowed");
      }
      argIndex += 1;
      invariant(argIndex > prevIndex, "gh api parser must advance");
      continue;
    }
    if (token === "-X" || token === "--method") {
      const method = args[argIndex + 1] ?? "";
      if (isReadonlyHttpMethod(method)) {
        argIndex += 2;
        invariant(argIndex > prevIndex, "gh api parser must advance");
        continue;
      }
      return block(`review-only step: gh api --method ${method} is not allowed`);
    }
    if (token.startsWith("--method=")) {
      const method = token.slice("--method=".length);
      if (isReadonlyHttpMethod(method)) {
        argIndex += 1;
        invariant(argIndex > prevIndex, "gh api parser must advance");
        continue;
      }
      return block(`review-only step: gh api ${token} is not allowed`);
    }
    if (token.startsWith("-X") && token.length > 2) {
      const method = token.startsWith("-X=") ? token.slice(3) : token.slice(2);
      if (isReadonlyHttpMethod(method)) {
        argIndex += 1;
        invariant(argIndex > prevIndex, "gh api parser must advance");
        continue;
      }
      return block(`review-only step: gh api ${token} is not allowed`);
    }
    if (POLICY.ghApiReadonlyValueFlags.has(token)) {
      if (args[argIndex + 1] === undefined) {
        return block(`review-only step: malformed gh api ${token} option`);
      }
      argIndex += 2;
      invariant(argIndex > prevIndex, "gh api parser must advance");
      continue;
    }
    if (
      isInlineValueFlag(token, POLICY.ghApiReadonlyValueFlags) ||
      POLICY.ghApiReadonlyBoolFlags.has(token) ||
      isInlineBoolFlag(token, POLICY.ghApiReadonlyBoolFlags)
    ) {
      argIndex += 1;
      invariant(argIndex > prevIndex, "gh api parser must advance");
      continue;
    }
    return block(`review-only step: gh api ${token} is not allowed`);
  }
  return ALLOW;
}

function checkGhArgs(args: readonly string[]): GuardDecision {
  invariant(args.length <= TOKENS_MAX, "gh args exceed token limit");
  const first = args[0];
  if (first === undefined) return ALLOW;
  if (first === "--help" || first === "--version") {
    if (args.length === 1) {
      return ALLOW;
    }
    return block(`review-only step: gh ${first} with extra arguments is not allowed`);
  }
  if (first === "help" || first === "version" || first === "status") {
    return ALLOW;
  }
  if (first === "api") {
    return checkGhApiArgs(args.slice(1));
  }
  const allowed = POLICY.ghReadonlySubcommands[first];
  const subcommand = args[1];
  if (args.length === 2 && subcommand === "--help") {
    return ALLOW;
  }
  if (allowed !== undefined && subcommand !== undefined && allowed.has(subcommand)) {
    return ALLOW;
  }
  return block(
    `review-only step: gh ${first}${subcommand !== undefined ? ` ${subcommand}` : ""} is not allowed`,
  );
}

type ParenScanResult =
  | { readonly ok: true; readonly end: number }
  | { readonly ok: false; readonly error: string };

function isWordBoundaryChar(character: string | undefined): boolean {
  return (
    character === undefined ||
    character === " " ||
    character === "\t" ||
    character === "\r" ||
    character === "\n" ||
    character === ";" ||
    character === "&" ||
    character === "|" ||
    character === "(" ||
    character === ")"
  );
}

function findMatchingParen(
  source: string,
  start: number,
  kindLabel: string,
  nestingRemaining: number = NESTING_MAX,
): ParenScanResult {
  invariant(source.length <= COMMAND_BYTES_MAX, "command source exceeds byte limit");
  invariant(start >= 1 && start <= source.length, "paren scan start out of bounds");
  invariant(source[start - 1] === "(", "paren scan must begin right after '('");
  if (nestingRemaining <= 0) {
    return {
      ok: false,
      error: "review-only step: shell command nesting exceeds limit",
    };
  }
  let depth = 1;
  let quote: "'" | '"' | null = null;
  let currentWord = "";
  let atWordStart = true;

  const flushWord = (): ParenScanResult | undefined => {
    const word = currentWord;
    currentWord = "";
    atWordStart = true;
    if (word === "case") {
      return {
        ok: false,
        error: `review-only step: case inside ${kindLabel} is not allowed`,
      };
    }
    return undefined;
  };

  for (let index = start; index < source.length; index += 1) {
    const character = source[index];
    if (character === undefined) break;
    if (quote === "'") {
      if (character === "'") quote = null;
      continue;
    }
    if (quote === '"') {
      if (character === "\\") {
        index += 1;
      } else if (character === "`") {
        return {
          ok: false,
          error: `review-only step: backtick inside ${kindLabel} is not allowed`,
        };
      } else if (character === "$" && source[index + 1] === "(") {
        const inner = findMatchingParen(source, index + 2, kindLabel, nestingRemaining - 1);
        if (!inner.ok) return inner;
        index = inner.end;
      } else if (character === '"') {
        quote = null;
      }
      continue;
    }
    if (character === "\\") {
      index += 1;
      atWordStart = false;
      continue;
    }
    if (character === "'" || character === '"') {
      quote = character;
      atWordStart = false;
      continue;
    }
    if (character === "`") {
      return {
        ok: false,
        error: `review-only step: backtick inside ${kindLabel} is not allowed`,
      };
    }
    if (character === "#" && atWordStart) {
      while (index < source.length && source[index] !== "\n") {
        index += 1;
      }
      const wordError = flushWord();
      if (wordError !== undefined) return wordError;
      continue;
    }
    if (character === "<" && source[index + 1] === "<") {
      return {
        ok: false,
        error: `review-only step: heredoc inside ${kindLabel} is not allowed`,
      };
    }
    if (character === "(") {
      const wordError = flushWord();
      if (wordError !== undefined) return wordError;
      depth += 1;
      continue;
    }
    if (character === ")") {
      const wordError = flushWord();
      if (wordError !== undefined) return wordError;
      depth -= 1;
      if (depth === 0) return { ok: true, end: index };
      continue;
    }
    if (isWordBoundaryChar(character)) {
      const wordError = flushWord();
      if (wordError !== undefined) return wordError;
      continue;
    }
    currentWord += character;
    atWordStart = false;
  }
  return { ok: false, error: `review-only step: unclosed ${kindLabel}` };
}

function findMatchingBacktick(source: string, start: number): ParenScanResult {
  invariant(source.length <= COMMAND_BYTES_MAX, "command source exceeds byte limit");
  invariant(start >= 1 && start <= source.length, "backtick scan start out of bounds");
  invariant(source[start - 1] === "`", "backtick scan must begin right after '`'");
  for (let index = start; index < source.length; index += 1) {
    const character = source[index];
    if (character === undefined) break;
    if (character === "\\") {
      const next = source[index + 1];
      if (next === "`" || next === undefined) {
        return {
          ok: false,
          error: "review-only step: escaped backtick inside command substitution is not allowed",
        };
      }
      index += 1;
      continue;
    }
    if (character === "'" || character === '"') {
      return {
        ok: false,
        error: "review-only step: quoted backtick command substitution is not allowed",
      };
    }
    if (character === "`") {
      return { ok: true, end: index };
    }
  }
  return { ok: false, error: "review-only step: unclosed backtick command" };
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
        const scanned = findMatchingParen(command, index + 2, "command substitution");
        if (!scanned.ok) {
          return { ok: false, error: scanned.error };
        }
        if (!pushNested(command.slice(index + 2, scanned.end))) {
          return {
            ok: false,
            error: "review-only step: shell command exceeds nested command limit",
          };
        }
        current += "$(...)";
        index = scanned.end;
        continue;
      }
      if (character === "`") {
        const scanned = findMatchingBacktick(command, index + 1);
        if (!scanned.ok) {
          return { ok: false, error: scanned.error };
        }
        if (!pushNested(command.slice(index + 1, scanned.end))) {
          return {
            ok: false,
            error: "review-only step: shell command exceeds nested command limit",
          };
        }
        current += "`...`";
        index = scanned.end;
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
      const scanned = findMatchingParen(command, index + 2, "command substitution");
      if (!scanned.ok) {
        return { ok: false, error: scanned.error };
      }
      if (!pushNested(command.slice(index + 2, scanned.end))) {
        return {
          ok: false,
          error: "review-only step: shell command exceeds nested command limit",
        };
      }
      current += "$(...)";
      inWord = true;
      index = scanned.end;
      continue;
    }
    if ((character === "<" || character === ">") && command[index + 1] === "(") {
      const scanned = findMatchingParen(command, index + 2, "process substitution");
      if (!scanned.ok) {
        return { ok: false, error: scanned.error };
      }
      if (!pushNested(command.slice(index + 2, scanned.end))) {
        return {
          ok: false,
          error: "review-only step: shell command exceeds nested command limit",
        };
      }
      current += `${character}(...)`;
      inWord = true;
      index = scanned.end;
      continue;
    }
    if (character === "`") {
      const scanned = findMatchingBacktick(command, index + 1);
      if (!scanned.ok) {
        return { ok: false, error: scanned.error };
      }
      if (!pushNested(command.slice(index + 1, scanned.end))) {
        return {
          ok: false,
          error: "review-only step: shell command exceeds nested command limit",
        };
      }
      current += "`...`";
      inWord = true;
      index = scanned.end;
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
    if (character === "<" && command[index + 1] === ">") {
      const isFdPrefix = inWord && /^\d+$/.test(current);
      if (isFdPrefix) {
        current = "";
        inWord = false;
      } else if (!pushWord()) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      if (!pushToken({ kind: "redir", value: "<>" })) {
        return { ok: false, error: "review-only step: shell command exceeds token limit" };
      }
      index += 1;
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

function splitShellSegments(tokens: readonly ShellToken[]): SegmentSplitResult {
  invariant(tokens.length <= TOKENS_MAX, "tokens exceed limit");
  const segments: ShellSegment[] = [];
  let words: string[] = [];
  let redirTargets: string[] = [];

  const pushSegment = (): boolean => {
    if (words.length === 0 && redirTargets.length === 0) {
      return true;
    }
    if (segments.length >= SEGMENTS_MAX) {
      return false;
    }
    segments.push({ words, redirTargets });
    words = [];
    redirTargets = [];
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
        return {
          ok: false,
          error: "review-only step: ambiguous output redirection is not allowed",
        };
      }
      redirTargets.push(next.value);
      tokenIndex += 1;
      continue;
    }
    if (token.kind === "redir_dup") {
      const next = tokens[tokenIndex + 1];
      if (next === undefined || next.kind !== "word") {
        return {
          ok: false,
          error: "review-only step: ambiguous output redirection is not allowed",
        };
      }
      if (!/^(?:-|\d+)$/.test(next.value)) {
        redirTargets.push(next.value);
      }
      tokenIndex += 1;
      continue;
    }
    words.push(token.value);
  }
  if (!pushSegment()) {
    return { ok: false, error: "review-only step: shell command has too many segments" };
  }
  invariant(segments.length <= SEGMENTS_MAX, "split segments exceeded segment limit");
  return { ok: true, segments };
}

function checkEnvAssignment(word: string): string | undefined {
  const equalsIndex = word.indexOf("=");
  if (equalsIndex <= 0) {
    return undefined;
  }
  const name = word.slice(0, equalsIndex);
  if (isDangerousEnvName(name)) {
    return `review-only step: setting ${name} is not allowed`;
  }
  return undefined;
}

function unwrapSegment(words: readonly string[]): UnwrappedSegment {
  invariant(words.length <= TOKENS_MAX, "segment words exceed token limit");
  let wordIndex = 0;
  let changedDir = false;
  while (wordIndex < words.length) {
    const prevIndex = wordIndex;
    const word = words[wordIndex];
    if (word === undefined) break;
    if (SHELL_PREFIX_KEYWORDS.has(word)) {
      wordIndex += 1;
      invariant(wordIndex > prevIndex, "wrapper unwrapper must advance");
      continue;
    }
    if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(word)) {
      const envError = checkEnvAssignment(word);
      if (envError !== undefined) {
        return { ok: false, error: envError };
      }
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
        if (
          flag === "-S" ||
          flag === "--split-string" ||
          flag.startsWith("--split-string=") ||
          (flag.startsWith("-S") && flag.length > 2)
        ) {
          return { ok: false, error: `review-only step: env ${flag} is not allowed` };
        }
        if (flag === "-C" || flag === "--chdir") {
          changedDir = true;
          wordIndex += 2;
          continue;
        }
        if (flag.startsWith("--chdir=") || (flag.startsWith("-C") && flag.length > 2)) {
          changedDir = true;
          wordIndex += 1;
          continue;
        }
        if (flag === "-u" || flag === "--unset" || flag === "-a" || flag === "--argv0") {
          wordIndex += 2;
          continue;
        }
        if (
          flag.startsWith("--unset=") ||
          flag.startsWith("--argv0=") ||
          (flag.startsWith("-u") && flag.length > 2) ||
          (flag.startsWith("-a") && flag.length > 2) ||
          flag === "-i" ||
          flag === "--ignore-environment" ||
          flag === "-0" ||
          flag === "--null" ||
          flag === "-v" ||
          flag === "--debug"
        ) {
          wordIndex += 1;
          continue;
        }
        if (/^[A-Za-z_][A-Za-z0-9_]*=/.test(flag)) {
          const envError = checkEnvAssignment(flag);
          if (envError !== undefined) {
            return { ok: false, error: envError };
          }
          wordIndex += 1;
          continue;
        }
        if (flag.startsWith("-")) {
          return { ok: false, error: `review-only step: env ${flag} is not allowed` };
        }
        break;
      }
    } else if (base === "timeout") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "--") {
          wordIndex += 1;
          break;
        }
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
        if (flag === "--") {
          wordIndex += 1;
          break;
        }
        if (flag === "-n" || flag === "--adjustment") {
          wordIndex += 2;
        } else {
          wordIndex += 1;
        }
      }
    } else if (base === "exec") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "--") {
          wordIndex += 1;
          break;
        }
        if (flag === "-a") {
          wordIndex += 2;
          continue;
        }
        if (flag === "-c" || flag === "-l") {
          wordIndex += 1;
          continue;
        }
        return { ok: false, error: `review-only step: exec ${flag} is not allowed` };
      }
    } else if (base === "time") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "--") {
          wordIndex += 1;
          break;
        }
        if (flag === "-p" || flag === "--portability") {
          wordIndex += 1;
          continue;
        }
        return { ok: false, error: `review-only step: time ${flag} is not allowed` };
      }
    } else if (base === "command") {
      while (wordIndex < words.length) {
        const flag = words[wordIndex];
        if (flag === undefined || !flag.startsWith("-")) break;
        if (flag === "--") {
          wordIndex += 1;
          break;
        }
        wordIndex += 1;
      }
    } else if (base === "nohup" || base === "builtin") {
      const flag = words[wordIndex];
      if (flag === "--") {
        wordIndex += 1;
      } else if (flag !== undefined && flag.startsWith("-")) {
        return { ok: false, error: `review-only step: ${base} ${flag} is not allowed` };
      }
    }
    invariant(wordIndex > prevIndex, "wrapper unwrapper must advance");
  }
  return { ok: true, words: words.slice(wordIndex), changedDir };
}

const FIND_DISALLOWED_PRIMARIES = new Set<string>([
  "-exec",
  "-execdir",
  "-ok",
  "-okdir",
  "-delete",
  "-fprint",
  "-fprint0",
  "-fprintf",
  "-fls",
]);

function skipSedDelimited(script: string, start: number, delim: string): number {
  let index = start;
  while (index < script.length) {
    const ch = script[index];
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === delim) {
      return index + 1;
    }
    index += 1;
  }
  return -1;
}

function checkSedScript(script: string): GuardDecision {
  let index = 0;
  while (index < script.length) {
    const prevIndex = index;
    while (
      index < script.length &&
      (script[index] === " " ||
        script[index] === "\t" ||
        script[index] === "\r" ||
        script[index] === "\n" ||
        script[index] === ";" ||
        script[index] === "{" ||
        script[index] === "}" ||
        script[index] === "!")
    ) {
      index += 1;
    }
    if (index >= script.length) break;

    if (script[index] === "#") {
      while (index < script.length && script[index] !== "\n") {
        index += 1;
      }
      continue;
    }

    // Skip sed address prefixes (line numbers, $, ~, +, ranges, and /regex/ or \<d>regex<d>).
    while (index < script.length) {
      const ch = script[index];
      if (
        ch === " " ||
        ch === "\t" ||
        ch === "," ||
        ch === "$" ||
        ch === "~" ||
        ch === "+" ||
        (ch !== undefined && ch >= "0" && ch <= "9")
      ) {
        index += 1;
        continue;
      }
      if (ch === "/") {
        const next = skipSedDelimited(script, index + 1, "/");
        if (next < 0) {
          return block("review-only step: unclosed regex in sed script is not allowed");
        }
        index = next;
        continue;
      }
      if (ch === "\\" && index + 1 < script.length) {
        const delim = script[index + 1];
        if (delim === undefined || delim === "\n") {
          return block("review-only step: invalid address delimiter in sed script");
        }
        const next = skipSedDelimited(script, index + 2, delim);
        if (next < 0) {
          return block("review-only step: unclosed regex in sed script is not allowed");
        }
        index = next;
        continue;
      }
      break;
    }

    while (
      index < script.length &&
      (script[index] === " " || script[index] === "\t" || script[index] === "!")
    ) {
      index += 1;
    }
    if (index >= script.length) break;

    const cmd = script[index];
    if (cmd === undefined || cmd === ";" || cmd === "\n" || cmd === "{" || cmd === "}") {
      index += 1;
      continue;
    }
    if (cmd === "e" || cmd === "w" || cmd === "W") {
      return block(`review-only step: sed ${cmd} command is not allowed`);
    }
    if (cmd === "s" || cmd === "y") {
      const delim = script[index + 1];
      if (delim === undefined || delim === "\n" || delim === "\\") {
        return block(`review-only step: invalid sed ${cmd} delimiter`);
      }
      const afterPattern = skipSedDelimited(script, index + 2, delim);
      if (afterPattern < 0) {
        return block(`review-only step: unclosed sed ${cmd} pattern`);
      }
      const afterReplacement = skipSedDelimited(script, afterPattern, delim);
      if (afterReplacement < 0) {
        return block(`review-only step: unclosed sed ${cmd} replacement`);
      }
      index = afterReplacement;
      if (cmd === "s") {
        while (
          index < script.length &&
          script[index] !== ";" &&
          script[index] !== "\n" &&
          script[index] !== "}"
        ) {
          const flag = script[index];
          if (flag === "e" || flag === "w" || flag === "W") {
            return block(`review-only step: sed s///${flag} flag is not allowed`);
          }
          index += 1;
        }
      }
    } else if (
      cmd === ":" ||
      cmd === "b" ||
      cmd === "t" ||
      cmd === "T" ||
      cmd === "r" ||
      cmd === "R"
    ) {
      index += 1;
      while (
        index < script.length &&
        script[index] !== ";" &&
        script[index] !== "\n" &&
        script[index] !== "}"
      ) {
        index += 1;
      }
    } else if (cmd === "a" || cmd === "c" || cmd === "i") {
      index += 1;
      while (index < script.length) {
        if (script[index] === "\\" && script[index + 1] === "\n") {
          index += 2;
          continue;
        }
        if (script[index] === "\n") {
          index += 1;
          break;
        }
        index += 1;
      }
    } else {
      index += 1;
      if (cmd === "q" || cmd === "Q" || cmd === "l") {
        while (
          index < script.length &&
          (script[index] === " " ||
            script[index] === "\t" ||
            (script[index] !== undefined && script[index]! >= "0" && script[index]! <= "9"))
        ) {
          index += 1;
        }
      }
    }
    invariant(index > prevIndex, "sed script parser must advance");
  }
  return ALLOW;
}

function checkSedArgs(args: readonly string[]): GuardDecision {
  const scripts: string[] = [];
  let sawExpressionFlag = false;
  let afterDoubleDash = false;
  let index = 0;
  while (index < args.length) {
    const arg = args[index];
    if (arg === undefined) break;
    if (!afterDoubleDash && arg === "--") {
      afterDoubleDash = true;
      index += 1;
      continue;
    }
    if (!afterDoubleDash && arg.startsWith("-") && arg.length > 1) {
      if (arg === "-i" || arg === "--in-place" || arg.startsWith("--in-place=")) {
        return block("review-only step: sed in-place edit is not allowed");
      }
      if (arg === "-f" || arg === "--file" || arg.startsWith("--file=")) {
        return block(`review-only step: sed ${arg} is not allowed`);
      }
      if (arg === "-e" || arg === "--expression") {
        const script = args[index + 1];
        if (script === undefined) {
          return block("review-only step: sed -e requires a script argument");
        }
        sawExpressionFlag = true;
        scripts.push(script);
        index += 2;
        continue;
      }
      if (arg.startsWith("--expression=")) {
        sawExpressionFlag = true;
        scripts.push(arg.slice("--expression=".length));
        index += 1;
        continue;
      }
      if (
        arg === "--quiet" ||
        arg === "--silent" ||
        arg === "--regexp-extended" ||
        arg === "--unbuffered" ||
        arg === "--null-data" ||
        arg === "--posix" ||
        arg === "--sandbox"
      ) {
        index += 1;
        continue;
      }
      if (!arg.startsWith("--")) {
        const flags = arg.slice(1);
        for (let flagIdx = 0; flagIdx < flags.length; flagIdx += 1) {
          const ch = flags[flagIdx];
          if (ch === "i") {
            return block("review-only step: sed in-place edit is not allowed");
          }
          if (ch === "f") {
            return block(`review-only step: sed ${arg} is not allowed`);
          }
          if (ch === "e") {
            const rest = flags.slice(flagIdx + 1);
            sawExpressionFlag = true;
            if (rest.length > 0) {
              scripts.push(rest);
            } else {
              const script = args[index + 1];
              if (script === undefined) {
                return block("review-only step: sed -e requires a script argument");
              }
              scripts.push(script);
              index += 1;
            }
            break;
          }
          if (ch !== "n" && ch !== "E" && ch !== "r" && ch !== "u" && ch !== "z") {
            return block(`review-only step: sed ${arg} is not allowed`);
          }
        }
        index += 1;
        continue;
      }
      return block(`review-only step: sed ${arg} is not allowed`);
    }
    if (!sawExpressionFlag && scripts.length === 0) {
      scripts.push(arg);
    }
    index += 1;
  }

  for (const script of scripts) {
    const decision = checkSedScript(script);
    if (decision.kind === "block") {
      return decision;
    }
  }
  return ALLOW;
}

function checkReadonlyShellCommand(
  commandName: string,
  args: readonly string[],
): GuardDecision {
  invariant(commandName.length > 0, "command name must not be empty");
  if (!POLICY.shellReadonlyCommands.has(commandName)) {
    return block(`review-only step: shell command \`${commandName}\` is not in the read-only allowlist`);
  }

  if (commandName === "find") {
    for (const arg of args) {
      if (FIND_DISALLOWED_PRIMARIES.has(arg)) {
        return block(`review-only step: find ${arg} is not allowed`);
      }
    }
  } else if (commandName === "sed") {
    return checkSedArgs(args);
  } else if (commandName === "rg") {
    for (const arg of args) {
      if (arg === "--") break;
      if (
        arg === "--pre" ||
        arg.startsWith("--pre=") ||
        arg === "--pre-glob" ||
        arg.startsWith("--pre-glob=")
      ) {
        return block(`review-only step: rg ${arg} is not allowed`);
      }
    }
  } else if (commandName === "sort") {
    for (const arg of args) {
      if (arg === "--") break;
      if (
        arg === "-o" ||
        arg === "--output" ||
        arg.startsWith("--output=") ||
        (arg.startsWith("-") && !arg.startsWith("--") && arg.slice(1).includes("o"))
      ) {
        return block(`review-only step: sort ${arg} is not allowed`);
      }
    }
  } else if (commandName === "uniq") {
    let positionals = 0;
    let afterDoubleDash = false;
    let skipNext = false;
    for (const arg of args) {
      if (skipNext) {
        skipNext = false;
        continue;
      }
      if (!afterDoubleDash && arg === "--") {
        afterDoubleDash = true;
        continue;
      }
      if (!afterDoubleDash && arg.startsWith("-") && arg.length > 1) {
        if (
          arg === "-f" ||
          arg === "-s" ||
          arg === "-w" ||
          arg === "--skip-fields" ||
          arg === "--skip-chars" ||
          arg === "--check-chars"
        ) {
          skipNext = true;
        }
        continue;
      }
      positionals += 1;
      if (positionals > 1) {
        return block("review-only step: uniq output file argument is not allowed");
      }
    }
  }

  return ALLOW;
}

function findInlineShellCommand(args: readonly string[]): string | undefined {
  let sawC = false;
  let index = 0;
  while (index < args.length) {
    const arg = args[index];
    if (arg === undefined) break;
    if (arg === "--") {
      index += 1;
      break;
    }
    if (arg === "-" || (!arg.startsWith("-") && !arg.startsWith("+"))) {
      break;
    }
    if (arg === "-o" || arg === "+o" || arg === "--rcfile" || arg === "--init-file") {
      index += 2;
      continue;
    }
    if (/^-[A-Za-z]*c[A-Za-z]*$/.test(arg)) {
      sawC = true;
      index += 1;
      continue;
    }
    index += 1;
  }
  if (!sawC) {
    return undefined;
  }
  return args[index];
}

function checkShellCommand(
  initialCommand: string,
  cwd: string,
  roots: readonly string[],
): GuardDecision {
  invariant(roots.length > 0, "worktree roots must not be empty");
  invariant(cwd.length > 0, "cwd must not be empty");

  const pending: Array<{ readonly command: string; readonly depth: number; readonly cwdDirty: boolean }> = [
    { command: initialCommand, depth: 0, cwdDirty: false },
  ];

  const enqueueSubcommand = (
    subcommand: string,
    nextDepth: number,
    cwdDirty: boolean,
  ): GuardDecision => {
    if (nextDepth > NESTING_MAX) {
      return block("review-only step: shell command nesting exceeds limit");
    }
    if (pending.length >= SUBCOMMANDS_MAX) {
      return block("review-only step: shell command exceeds nested command limit");
    }
    pending.push({ command: subcommand, depth: nextDepth, cwdDirty });
    return ALLOW;
  };

  for (let pendingIndex = 0; pendingIndex < pending.length; pendingIndex += 1) {
    invariant(pendingIndex < SUBCOMMANDS_MAX, "pending subcommand index exceeded limit");
    const entry = pending[pendingIndex];
    if (entry === undefined) break;

    if (entry.depth > NESTING_MAX) {
      return block("review-only step: shell command nesting exceeds limit");
    }
    if (entry.command.trim().length === 0) {
      return block("review-only step: empty shell command");
    }
    if (
      entry.command.length > COMMAND_BYTES_MAX ||
      Buffer.byteLength(entry.command, "utf8") > COMMAND_BYTES_MAX
    ) {
      return block("review-only step: shell command exceeds byte limit");
    }

    const parsed = tokenizeShell(entry.command);
    if (!parsed.ok) {
      return block(parsed.error);
    }

    const split = splitShellSegments(parsed.tokens);
    if (!split.ok) {
      return block(split.error);
    }

    let commandCwdDirty = entry.cwdDirty;
    for (const rawSegment of split.segments) {
      const unwrapped = unwrapSegment(rawSegment.words);
      if (!unwrapped.ok) {
        return block(unwrapped.error);
      }
      const effectiveCwdDirty = commandCwdDirty || unwrapped.changedDir;

      for (const target of rawSegment.redirTargets) {
        const redirDecision = checkShellWriteTarget(
          target,
          cwd,
          roots,
          effectiveCwdDirty,
          `review-only step: output redirection into the worktree (${target}) is not allowed`,
        );
        if (redirDecision.kind === "block") {
          return redirDecision;
        }
      }

      const first = unwrapped.words[0];
      if (first === undefined) continue;
      const commandName = basename(first);
      const args = unwrapped.words.slice(1);

      if (DIR_CHANGING_COMMANDS.has(commandName)) {
        commandCwdDirty = true;
        continue;
      }
      if (commandName === "eval") {
        return block("review-only step: eval is not allowed");
      }
      if (commandName === "git") {
        const gitDecision = checkGitArgs(args);
        if (gitDecision.kind === "block") return gitDecision;
        continue;
      }
      if (commandName === "gh") {
        const ghDecision = checkGhArgs(args);
        if (ghDecision.kind === "block") return ghDecision;
        continue;
      }
      if (
        commandName === "sh" ||
        commandName === "bash" ||
        commandName === "dash" ||
        commandName === "zsh"
      ) {
        const subcommand = findInlineShellCommand(args);
        if (subcommand === undefined) {
          return block(`review-only step: non-inline ${commandName} invocation is not allowed`);
        }
        const enqueueDecision = enqueueSubcommand(subcommand, entry.depth + 1, effectiveCwdDirty);
        if (enqueueDecision.kind === "block") return enqueueDecision;
        continue;
      }
      const allowlistDecision = checkReadonlyShellCommand(commandName, args);
      if (allowlistDecision.kind === "block") return allowlistDecision;
    }

    for (const nestedCommand of parsed.nested) {
      const enqueueDecision = enqueueSubcommand(nestedCommand, entry.depth + 1, commandCwdDirty);
      if (enqueueDecision.kind === "block") {
        return enqueueDecision;
      }
    }
  }
  return ALLOW;
}

function parseToolCall(event: unknown): PiToolCall {
  if (!isRecord(event)) {
    return { kind: "denied", reason: "review-only step: unrecognized tool call" };
  }
  const toolName = event["toolName"];
  if (typeof toolName !== "string" || toolName.length === 0) {
    return { kind: "denied", reason: "review-only step: unrecognized tool call" };
  }
  if (toolName === "edit") {
    return { kind: "denied", reason: "review-only step: editing files is not allowed" };
  }
  if (toolName === "write") {
    const input = event["input"];
    const targetPath = isRecord(input) ? input["path"] : undefined;
    if (typeof targetPath !== "string" || targetPath.trim().length === 0) {
      return { kind: "denied", reason: "review-only step: write path is missing" };
    }
    return { kind: "write", path: targetPath };
  }
  if (toolName === "bash") {
    const input = event["input"];
    const command = isRecord(input) ? input["command"] : undefined;
    if (typeof command !== "string") {
      return { kind: "denied", reason: "review-only step: bash command is missing" };
    }
    return { kind: "bash", command };
  }
  if (READONLY_PI_TOOLS.has(toolName)) {
    return { kind: "readonly_tool" };
  }
  return { kind: "denied", reason: `review-only step: tool ${toolName} is not allowed` };
}

export function checkToolCall(
  event: unknown,
  cwd: string = process.cwd(),
): BlockDecision | undefined {
  invariant(CANONICAL_WORKTREE_ROOTS.length > 0, "canonical worktree roots must not be empty");
  const parsed = parseToolCall(event);
  switch (parsed.kind) {
    case "readonly_tool":
      return undefined;
    case "denied":
      return { block: true, reason: parsed.reason };
    case "write":
      if (isInsideWorktree(parsed.path, cwd, CANONICAL_WORKTREE_ROOTS)) {
        return {
          block: true,
          reason: `review-only step: writing inside the worktree (${parsed.path}) is not allowed`,
        };
      }
      return undefined;
    case "bash": {
      const decision = checkShellCommand(parsed.command, cwd, CANONICAL_WORKTREE_ROOTS);
      if (decision.kind === "block") {
        return { block: true, reason: decision.reason };
      }
      return undefined;
    }
    default:
      return assertNever(parsed);
  }
}

export default function reviewOnlyGuard(pi: PiExtensionApi): void {
  invariant(CANONICAL_WORKTREE_ROOTS.length > 0, "canonical worktree roots must not be empty");
  pi.on("tool_call", async (event: unknown) => {
    try {
      return checkToolCall(event);
    } catch {
      return { block: true, reason: "review-only step: tool call guard failed closed" };
    }
  });
}
