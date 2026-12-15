{ pkgs }:
let
  checker = pkgs.writeText "lune-site.mjs" ''
    import assert from "node:assert/strict";
    import fs from "node:fs";
    import path from "node:path";
    import vm from "node:vm";

    const HASH = String.fromCharCode(35);
    const VOID_TAGS = new Set([
      "area",
      "base",
      "br",
      "col",
      "embed",
      "hr",
      "img",
      "input",
      "link",
      "meta",
      "param",
      "source",
      "track",
      "wbr",
    ]);

    function fail(message) {
      throw new Error("lune-site: " + message);
    }

    function readRequiredFile(siteDir, relPath) {
      const fullPath = path.join(siteDir, relPath);
      if (!fs.existsSync(fullPath) || !fs.statSync(fullPath).isFile()) {
        fail("missing required file " + relPath);
      }
      const content = fs.readFileSync(fullPath, "utf8");
      if (content.trim().length === 0) {
        fail("file is empty: " + relPath);
      }
      return content;
    }

    function decodeEntities(text) {
      return text
        .replace(/&amp;/g, "&")
        .replace(/&lt;/g, "<")
        .replace(/&gt;/g, ">")
        .replace(/&quot;/g, "\"")
        .replace(/&apos;/g, "'")
        .replace(/&mdash;/g, "\u2014");
    }

    function isExternalRef(ref) {
      return (
        /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(ref) ||
        ref.startsWith("//")
      );
    }

    function assertLocalPath(siteDir, rawTarget, sourceLabel, expectDirectory) {
      const stripped = rawTarget.split(HASH)[0].split("?")[0].trim();
      if (stripped.length === 0) {
        fail(sourceLabel + " references empty local path: " + rawTarget);
      }
      const relative = stripped.startsWith("/") ? stripped.slice(1) : stripped;
      const resolvedSite = path.resolve(siteDir);
      const resolvedTarget = path.resolve(resolvedSite, relative);
      const prefix = resolvedSite + path.sep;
      if (resolvedTarget !== resolvedSite && !resolvedTarget.startsWith(prefix)) {
        fail(sourceLabel + " escapes site directory: " + rawTarget);
      }
      if (!fs.existsSync(resolvedTarget)) {
        fail(sourceLabel + " references missing path: " + rawTarget);
      }
      const stat = fs.statSync(resolvedTarget);
      if (expectDirectory) {
        if (!stat.isDirectory()) {
          fail(sourceLabel + " expected directory at: " + rawTarget);
        }
      } else if (!stat.isFile() && !stat.isDirectory()) {
        fail(sourceLabel + " references invalid path: " + rawTarget);
      }
    }

    function parseAttributes(attrSource) {
      const attrs = new Map();
      const attrRegex = /([^\s=/>"']+)\s*(?:=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
      let match;
      while ((match = attrRegex.exec(attrSource)) !== null) {
        const name = match[1].toLowerCase();
        const value = match[2] ?? match[3] ?? match[4] ?? "";
        attrs.set(name, decodeEntities(value));
      }
      return attrs;
    }

    function createElementNode(tagName, attrs, documentRef, isConnected) {
      const attributes = new Map(attrs);
      const listeners = new Map();
      const children = [];
      let textValue = "";
      let connected = isConnected;

      const element = {
        tagName: tagName.toUpperCase(),
        style: {},
        value: "",
        children,
        get id() {
          return attributes.get("id") ?? "";
        },
        set id(next) {
          attributes.set("id", String(next));
        },
        get hidden() {
          return attributes.has("hidden");
        },
        set hidden(next) {
          if (next) {
            attributes.set("hidden", "");
          } else {
            attributes.delete("hidden");
          }
        },
        get isConnected() {
          return connected;
        },
        get textContent() {
          if (children.length === 0) {
            return textValue;
          }
          return textValue + children.map((child) => child.textContent).join("");
        },
        set textContent(next) {
          textValue = String(next);
          children.length = 0;
        },
        appendText(chunk) {
          textValue += chunk;
        },
        getAttribute(name) {
          const key = String(name).toLowerCase();
          return attributes.has(key) ? attributes.get(key) : null;
        },
        setAttribute(name, value) {
          attributes.set(String(name).toLowerCase(), String(value));
        },
        hasAttribute(name) {
          return attributes.has(String(name).toLowerCase());
        },
        removeAttribute(name) {
          attributes.delete(String(name).toLowerCase());
        },
        appendChild(child) {
          children.push(child);
          child._setConnected(true);
          return child;
        },
        removeChild(child) {
          const index = children.indexOf(child);
          if (index === -1) {
            fail("removeChild called for non-child element");
          }
          children.splice(index, 1);
          child._setConnected(false);
          return child;
        },
        addEventListener(type, listener) {
          if (!listeners.has(type)) {
            listeners.set(type, []);
          }
          listeners.get(type).push(listener);
        },
        dispatchEvent(type, eventObj) {
          const handlers = listeners.get(type) ?? [];
          for (const handler of handlers) {
            handler(eventObj);
          }
        },
        focus() {
          documentRef.activeElement = element;
          element._focusCount += 1;
        },
        select() {
          element._selected = true;
        },
        setSelectionRange(start, end) {
          element._selectionRange = [start, end];
        },
        _focusCount: 0,
        _selected: false,
        _selectionRange: null,
        _setConnected(next) {
          connected = next;
        },
      };

      return element;
    }

    function parseHtmlDocument(htmlSource, documentRef) {
      if (!/<!doctype\s+html>/i.test(htmlSource)) {
        fail("index.html must declare <!DOCTYPE html>");
      }

      const elements = [];
      const stack = [];
      const tokenRegex = /<\/([a-zA-Z][a-zA-Z0-9-]*)\s*>|<([a-zA-Z][a-zA-Z0-9-]*)((?:\s+[^>"']*(?:"[^"]*"|'[^']*')?)*?)\s*(\/?)>/g;
      let lastIndex = 0;
      let match;

      while ((match = tokenRegex.exec(htmlSource)) !== null) {
        if (match.index > lastIndex && stack.length > 0) {
          const textChunk = decodeEntities(htmlSource.slice(lastIndex, match.index));
          stack[stack.length - 1].appendText(textChunk);
        }
        lastIndex = tokenRegex.lastIndex;

        if (match[1]) {
          const closeTag = match[1].toLowerCase();
          if (VOID_TAGS.has(closeTag)) {
            continue;
          }
          if (stack.length === 0 || stack[stack.length - 1].tagName.toLowerCase() !== closeTag) {
            fail("mismatched closing tag </" + closeTag + "> in index.html");
          }
          stack.pop();
          continue;
        }

        const tagName = match[2].toLowerCase();
        const attrs = parseAttributes(match[3] ?? "");
        const selfClosing = match[4] === "/" || VOID_TAGS.has(tagName);
        const node = createElementNode(tagName, attrs, documentRef, true);
        elements.push(node);
        if (stack.length > 0) {
          stack[stack.length - 1].children.push(node);
        }
        if (!selfClosing) {
          stack.push(node);
        }
      }

      if (stack.length !== 0) {
        fail("unclosed HTML tag <" + stack[stack.length - 1].tagName.toLowerCase() + "> in index.html");
      }

      return elements;
    }

    function verifyHtmlAssetsAndFragments(siteDir, elements) {
      const ids = new Set();
      for (const el of elements) {
        if (el.id.length > 0) {
          if (ids.has(el.id)) {
            fail("duplicate element id in index.html: " + el.id);
          }
          ids.add(el.id);
        }
      }

      for (const el of elements) {
        for (const attrName of ["href", "src"]) {
          const value = el.getAttribute(attrName);
          if (value === null) {
            continue;
          }
          const trimmed = value.trim();
          if (trimmed.length === 0) {
            fail("empty " + attrName + " attribute on <" + el.tagName.toLowerCase() + ">");
          }
          if (isExternalRef(trimmed)) {
            continue;
          }
          if (trimmed.startsWith(HASH)) {
            const targetId = trimmed.slice(1);
            if (targetId !== "top" && !ids.has(targetId)) {
              fail("broken fragment href in index.html: " + trimmed);
            }
            continue;
          }
          assertLocalPath(siteDir, trimmed, "index.html " + attrName, false);
        }
      }
    }

    function verifyCss(siteDir, cssSource) {
      let depth = 0;
      let quote = null;
      let escaped = false;
      for (let i = 0; i < cssSource.length; i += 1) {
        const ch = cssSource[i];
        if (escaped) {
          escaped = false;
          continue;
        }
        if (quote !== null) {
          if (ch === "\\") {
            escaped = true;
          } else if (ch === quote) {
            quote = null;
          }
          continue;
        }
        if (ch === "\"" || ch === "'") {
          quote = ch;
        } else if (ch === "{") {
          depth += 1;
        } else if (ch === "}") {
          depth -= 1;
          if (depth < 0) {
            fail("unexpected closing brace in styles.css");
          }
        }
      }
      if (quote !== null) {
        fail("unclosed string literal in styles.css");
      }
      if (depth !== 0) {
        fail("unclosed brace in styles.css");
      }

      const urlRegex = /url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]+))\s*\)/gi;
      let match;
      while ((match = urlRegex.exec(cssSource)) !== null) {
        const target = (match[1] ?? match[2] ?? match[3] ?? "").trim();
        if (target.length === 0 || isExternalRef(target) || target.startsWith(HASH)) {
          continue;
        }
        assertLocalPath(siteDir, target, "styles.css url()", false);
      }
    }

    function verifyDockerfile(siteDir, dockerfileSource) {
      const rawLines = dockerfileSource.split(/\r?\n/);
      const logicalLines = [];
      let current = "";
      for (const rawLine of rawLines) {
        const trimmed = rawLine.trim();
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

      let copyCount = 0;
      for (const line of logicalLines) {
        const copyMatch = /^COPY\s+(.+)$/i.exec(line);
        if (!copyMatch) {
          continue;
        }
        copyCount += 1;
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
          assertLocalPath(siteDir, src, "Dockerfile COPY", src.endsWith("/"));
        }
      }

      if (copyCount === 0) {
        fail("Dockerfile must contain at least one COPY instruction");
      }
    }

    async function flushMicrotasks() {
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
    }

    function assertModeState(tabs, panels, activeIndex) {
      for (let i = 0; i < tabs.length; i += 1) {
        const isActive = i === activeIndex;
        assert.equal(
          tabs[i].getAttribute("aria-selected"),
          isActive ? "true" : "false",
          "tab " + i + " aria-selected mismatch for activeIndex " + activeIndex
        );
        assert.equal(
          tabs[i].getAttribute("tabindex"),
          isActive ? "0" : "-1",
          "tab " + i + " tabindex mismatch for activeIndex " + activeIndex
        );
        assert.equal(
          panels[i].hidden,
          !isActive,
          "panel " + i + " hidden mismatch for activeIndex " + activeIndex
        );
      }
    }

    async function verifyRuntimeBehavior(htmlSource, appJsSource) {
      let execCommandResult = true;
      let execCommandCalls = 0;
      const timers = new Map();
      let nextTimerId = 1;

      const documentRef = {
        body: null,
        activeElement: null,
        getElementById(id) {
          for (const el of elements) {
            if (el.id === id) {
              return el;
            }
          }
          return null;
        },
        querySelectorAll(selector) {
          if (selector.startsWith(".")) {
            const className = selector.slice(1);
            return elements.filter((el) => {
              const cls = el.getAttribute("class") ?? "";
              return cls.split(/\s+/).includes(className);
            });
          }
          if (selector.startsWith(HASH)) {
            const found = documentRef.getElementById(selector.slice(1));
            return found ? [found] : [];
          }
          const lower = selector.toLowerCase();
          return elements.filter((el) => el.tagName.toLowerCase() === lower);
        },
        createElement(tagName) {
          return createElementNode(tagName, new Map(), documentRef, false);
        },
        execCommand(command) {
          assert.equal(command, "copy", "unexpected execCommand: " + command);
          execCommandCalls += 1;
          return execCommandResult;
        },
      };

      const elements = parseHtmlDocument(htmlSource, documentRef);
      const bodyEl = elements.find((el) => el.tagName === "BODY");
      if (!bodyEl) {
        fail("index.html must contain a <body> element");
      }
      documentRef.body = bodyEl;

      const windowRef = {
        setTimeout(fn, delay) {
          assert.equal(typeof fn, "function", "setTimeout callback must be a function");
          assert.equal(typeof delay, "number", "setTimeout delay must be a number");
          const id = nextTimerId;
          nextTimerId += 1;
          timers.set(id, { fn, delay });
          return id;
        },
        clearTimeout(id) {
          timers.delete(id);
        },
      };

      let clipboardCalls = [];
      let clipboardShouldResolve = true;
      const navigatorRef = {
        clipboard: {
          writeText(text) {
            clipboardCalls.push(text);
            return clipboardShouldResolve
              ? Promise.resolve()
              : Promise.reject(new Error("clipboard denied"));
          },
        },
      };

      const sandbox = {
        document: documentRef,
        window: windowRef,
        navigator: navigatorRef,
        console,
        Set,
        Object,
        Array,
        Number,
        Error,
        Promise,
      };

      vm.runInNewContext(appJsSource, sandbox, { filename: "site/app.js" });

      const copyBtn = documentRef.getElementById("copy-btn");
      const installCmd = documentRef.getElementById("install-cmd");
      const copyStatus = documentRef.getElementById("copy-status");
      assert.ok(copyBtn && installCmd && copyStatus, "copy elements must exist");
      const expectedCommand = installCmd.textContent.trim();

      documentRef.activeElement = copyBtn;
      copyBtn.dispatchEvent("click", {});
      await flushMicrotasks();
      assert.deepEqual(clipboardCalls, [expectedCommand], "clipboard.writeText should receive install command");
      assert.equal(copyBtn.textContent, "Copied");
      assert.equal(copyStatus.textContent, "Copied install command to clipboard.");
      assert.equal(timers.size, 1, "copied state must schedule a reset timer");

      const firstTimerEntry = Array.from(timers.entries())[0];
      timers.delete(firstTimerEntry[0]);
      firstTimerEntry[1].fn();
      assert.equal(copyBtn.textContent, "Copy");
      assert.equal(copyStatus.textContent, "");
      assert.equal(timers.size, 0, "idle state must not hold a timer");

      clipboardShouldResolve = false;
      execCommandResult = true;
      const bodyChildrenBefore = bodyEl.children.length;
      documentRef.activeElement = copyBtn;
      copyBtn.dispatchEvent("click", {});
      await flushMicrotasks();
      assert.equal(execCommandCalls, 1, "rejected clipboard must invoke fallback execCommand");
      assert.equal(copyBtn.textContent, "Copied");
      assert.equal(copyStatus.textContent, "Copied install command to clipboard.");
      assert.equal(bodyEl.children.length, bodyChildrenBefore, "fallback textarea must be removed from body");
      assert.equal(documentRef.activeElement, copyBtn, "fallback must restore previous focus");

      execCommandResult = false;
      copyBtn.dispatchEvent("click", {});
      await flushMicrotasks();
      assert.equal(execCommandCalls, 2);
      assert.equal(copyBtn.textContent, "Failed");
      assert.equal(copyStatus.textContent, "Select and copy the command manually.");
      assert.equal(bodyEl.children.length, bodyChildrenBefore);

      navigatorRef.clipboard = undefined;
      execCommandResult = true;
      copyBtn.dispatchEvent("click", {});
      await flushMicrotasks();
      assert.equal(execCommandCalls, 3, "missing navigator.clipboard must use fallback");
      assert.equal(copyBtn.textContent, "Copied");
      assert.equal(copyStatus.textContent, "Copied install command to clipboard.");

      const tabs = documentRef.querySelectorAll(".mode-tab");
      assert.equal(tabs.length, 4, "expected 4 mode tabs");
      const panels = tabs.map((tab) => {
        const panel = documentRef.getElementById(tab.getAttribute("aria-controls"));
        assert.ok(panel, "mode tab must control an existing panel");
        return panel;
      });

      assertModeState(tabs, panels, 0);

      for (const targetIndex of [1, 2, 3, 0]) {
        const focusBefore = tabs[targetIndex]._focusCount;
        tabs[targetIndex].dispatchEvent("click", {});
        assertModeState(tabs, panels, targetIndex);
        assert.equal(tabs[targetIndex]._focusCount, focusBefore, "click should not force focus()");
      }

      const keyTransitions = [
        { from: 0, key: "ArrowRight", to: 1 },
        { from: 1, key: "ArrowRight", to: 2 },
        { from: 2, key: "ArrowRight", to: 3 },
        { from: 3, key: "ArrowRight", to: 0 },
        { from: 0, key: "ArrowLeft", to: 3 },
        { from: 3, key: "Home", to: 0 },
        { from: 0, key: "End", to: 3 },
      ];

      for (const step of keyTransitions) {
        let prevented = false;
        const focusBefore = tabs[step.to]._focusCount;
        tabs[step.from].dispatchEvent("keydown", {
          key: step.key,
          preventDefault() {
            prevented = true;
          },
        });
        assert.equal(prevented, true, step.key + " must call preventDefault()");
        assertModeState(tabs, panels, step.to);
        assert.equal(tabs[step.to]._focusCount, focusBefore + 1, step.key + " must focus target tab");
        assert.equal(documentRef.activeElement, tabs[step.to]);
      }

      let tabPrevented = false;
      tabs[3].dispatchEvent("keydown", {
        key: "Tab",
        preventDefault() {
          tabPrevented = true;
        },
      });
      assert.equal(tabPrevented, false, "unhandled key must not call preventDefault()");
      assertModeState(tabs, panels, 3);
    }

    async function main() {
      const siteDir = process.argv[2];
      if (!siteDir) {
        fail("usage: lune-site <site-dir>");
      }

      const htmlSource = readRequiredFile(siteDir, "index.html");
      const cssSource = readRequiredFile(siteDir, "styles.css");
      const appJsSource = readRequiredFile(siteDir, "app.js");
      const dockerfileSource = readRequiredFile(siteDir, "Dockerfile");

      const dummyDoc = { activeElement: null };
      const elements = parseHtmlDocument(htmlSource, dummyDoc);
      verifyHtmlAssetsAndFragments(siteDir, elements);
      verifyCss(siteDir, cssSource);
      verifyDockerfile(siteDir, dockerfileSource);
      await verifyRuntimeBehavior(htmlSource, appJsSource);
    }

    main().catch((error) => {
      console.error(error instanceof Error ? error.message : String(error));
      process.exit(1);
    });
  '';
in
pkgs.writeShellApplication {
  name = "lune-site";
  runtimeInputs = [ pkgs.nodejs ];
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
    node --check "$site_dir/app.js"
    exec node ${checker} "$site_dir"
  '';
}
