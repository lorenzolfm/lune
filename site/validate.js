"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");

const PAGE_URL = new URL("https://lune.lorenzo.sh/index.html");
const SCRIPT_TIMEOUT_MS = 5000;
const RAW_TEXT_TAGS = new Set(["script", "style", "textarea", "title", "noscript"]);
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
  "wbr"
]);

function parseAttributes(rawAttributes) {
  const attrs = Object.create(null);
  const attrPattern = /([a-zA-Z_:][a-zA-Z0-9_.:-]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;
  for (const match of rawAttributes.matchAll(attrPattern)) {
    const name = match[1].toLowerCase();
    const value = match[2] ?? match[3] ?? match[4] ?? "";
    assert(!Object.hasOwn(attrs, name), "duplicate HTML attribute: " + name);
    attrs[name] = value;
  }
  return attrs;
}

function createElement(tagName, attrs, documentState, startOffset) {
  const listeners = Object.create(null);
  const element = {
    tagName: tagName.toUpperCase(),
    startOffset,
    textContent: "",
    isConnected: true,
    get id() {
      return attrs.id ?? "";
    },
    get hidden() {
      return Object.hasOwn(attrs, "hidden");
    },
    set hidden(value) {
      if (value) {
        attrs.hidden = "";
      } else {
        delete attrs.hidden;
      }
    },
    getAttribute(name) {
      const key = String(name).toLowerCase();
      return attrs[key] ?? null;
    },
    setAttribute(name, value) {
      const key = String(name).toLowerCase();
      attrs[key] = String(value);
    },
    addEventListener(eventType, listener) {
      if (!Object.hasOwn(listeners, eventType)) {
        listeners[eventType] = [];
      }
      listeners[eventType].push(listener);
    },
    dispatchEvent(eventType, eventObject) {
      const handlers = listeners[eventType] ?? [];
      for (const handler of handlers) {
        handler(eventObject ?? {});
      }
    },
    focus() {
      documentState.activeElement = element;
    }
  };
  return element;
}

function parseHtmlDocument(htmlSource) {
  const elements = [];
  const elementsById = new Map();
  const stack = [];
  const documentState = {
    activeElement: null,
    body: null
  };

  const tagPattern = /<!--[\s\S]*?(?:-->|$)|<(\/?)([a-zA-Z][a-zA-Z0-9-]*)\b((?:"[^"]*"|'[^']*'|[^>"'])*)>/g;
  let templateDepth = 0;
  let lastIndex = 0;
  let match;

  while ((match = tagPattern.exec(htmlSource)) !== null) {
    const textChunk = htmlSource.slice(lastIndex, match.index);
    if (textChunk.length > 0 && templateDepth === 0) {
      for (const openElement of stack) {
        openElement.textContent += textChunk;
      }
    }

    lastIndex = tagPattern.lastIndex;
    if (match[0].startsWith("<!--")) {
      continue;
    }
    const isClosing = match[1] === "/";
    const tagName = match[2].toLowerCase();
    const rawAttributes = match[3];
    if (!isClosing && RAW_TEXT_TAGS.has(tagName)) {
      const closingTag = new RegExp("</" + tagName + "\\s*>", "ig");
      closingTag.lastIndex = lastIndex;
      const closing = closingTag.exec(htmlSource);
      assert(closing, "missing closing tag for " + tagName);
      tagPattern.lastIndex = closing.index;
    }
    if (tagName === "template" || templateDepth > 0) {
      if (tagName === "template") {
        templateDepth += isClosing ? -1 : 1;
        assert(templateDepth >= 0, "unexpected closing template tag");
      }
      continue;
    }

    if (isClosing) {
      for (let index = stack.length - 1; index >= 0; index -= 1) {
        if (stack[index].tagName.toLowerCase() === tagName) {
          stack.splice(index);
          break;
        }
      }
    } else {
      const attrs = parseAttributes(rawAttributes);
      const element = createElement(tagName, attrs, documentState, match.index);
      elements.push(element);
      if (tagName === "body") {
        documentState.body = element;
      }
      if (element.id.length > 0) {
        assert.equal(
          elementsById.has(element.id),
          false,
          "duplicate element id in site/index.html: " + element.id
        );
        elementsById.set(element.id, element);
      }
      if (!VOID_TAGS.has(tagName)) {
        stack.push(element);
      }
    }
  }
  assert.equal(templateDepth, 0, "unclosed HTML template");

  const document = {
    get body() {
      return documentState.body;
    },
    get activeElement() {
      return documentState.activeElement;
    },
    getElementById(id) {
      return elementsById.get(id) ?? null;
    },
    querySelectorAll(selector) {
      assert(selector.startsWith("."), "unsupported selector in site validator: " + selector);
      const targetClass = selector.slice(1);
      return elements.filter((element) => {
        const classAttr = element.getAttribute("class");
        if (classAttr === null) {
          return false;
        }
        return classAttr.split(/\s+/).includes(targetClass);
      });
    }
  };

  return { document, elements };
}

function validateTabClicks(document) {
  const tabs = document.querySelectorAll(".mode-tab");
  assert(tabs.length > 1, "expected interactive mode tabs");
  const initial = tabs.findIndex((tab) => tab.getAttribute("aria-selected") === "true");
  assert(initial >= 0, "expected a selected mode tab");
  for (let offset = 0; offset <= tabs.length; offset += 1) {
    const active = tabs[(initial + offset) % tabs.length];
    if (offset > 0) active.dispatchEvent("click");
    for (const tab of tabs) {
      const selected = tab === active;
      const panel = document.getElementById(tab.getAttribute("aria-controls"));
      assert(panel, "missing panel for " + tab.id);
      assert.equal(tab.getAttribute("aria-selected"), String(selected), tab.id);
      assert.equal(tab.getAttribute("tabindex"), selected ? "0" : "-1", tab.id);
      assert.equal(panel.hidden, !selected, panel.id);
    }
  }
}

function siteFile(root, pathname) {
  const asset = path.join(root, decodeURIComponent(pathname));
  assert(fs.statSync(asset, { throwIfNoEntry: false })?.isFile(), "missing site file: " + pathname);
  const file = fs.realpathSync(asset);
  assert(file.startsWith(root + path.sep), "asset outside the site: " + pathname);
  return file;
}

function validateReferences(root, elements, appFile) {
  const base = elements.find((element) => element.tagName === "BASE" && element.getAttribute("href") !== null);
  const baseUrl = base ? new URL(base.getAttribute("href"), PAGE_URL) : PAGE_URL;
  let appScript;
  for (const element of elements) {
    if (element === base) continue;
    for (const attrName of ["src", "href"]) {
      const reference = element.getAttribute(attrName);
      if (reference === null) continue;
      if (attrName === "src") assert(reference.trim().length > 0, "empty src on " + element.tagName);
      const url = new URL(reference, baseUrl);
      if (url.origin !== PAGE_URL.origin) continue;
      const file = siteFile(root, url.pathname.endsWith("/") ? url.pathname + "index.html" : url.pathname);
      if (element.tagName === "SCRIPT" && attrName === "src" && file === appFile) {
        const type = (element.getAttribute("type") || "").trim().toLowerCase();
        if (["", "text/javascript", "application/javascript", "module"].includes(type) &&
            element.getAttribute("nomodule") === null) {
          assert(!appScript, "index.html loads app.js twice");
          appScript = element;
        }
      }
    }
  }
  assert(appScript, "expected an active script loading app.js in index.html");
  return appScript;
}

function validateSite(directory) {
  const root = fs.realpathSync(directory);
  const html = fs.readFileSync(siteFile(root, PAGE_URL.pathname), "utf8");
  const { document, elements } = parseHtmlDocument(html);
  const appFile = siteFile(root, "/app.js");
  const appScript = validateReferences(root, elements, appFile);
  const deferred = appScript.getAttribute("defer") !== null ||
    appScript.getAttribute("type")?.trim().toLowerCase() === "module";
  const initialDocument = deferred && appScript.getAttribute("async") === null
    ? document
    : parseHtmlDocument(html.slice(0, appScript.startOffset)).document;
  const context = vm.createContext({
    document: initialDocument,
    window: {},
    navigator: {}
  });
  vm.runInContext(fs.readFileSync(appFile, "utf8"), context, {
    filename: "site/app.js", timeout: SCRIPT_TIMEOUT_MS
  });
  context.validateTabClicks = () => validateTabClicks(initialDocument);
  vm.runInContext("validateTabClicks()", context, { timeout: SCRIPT_TIMEOUT_MS });
}

function main() {
  if (process.argv.length === 3) {
    validateSite(process.argv[2]);
    return;
  }
  assert.equal(process.argv.length, 2, "usage: node site/validate.js [document-root]");
  const imageRoot = fs.mkdtempSync(path.join(os.tmpdir(), "lune-site-"));
  try {
    execFileSync("docker", [
      "buildx", "build", "--platform", "linux/arm64", "--output", "type=local,dest=" + imageRoot, __dirname
    ], { stdio: "inherit" });
    validateSite(path.join(imageRoot, "usr/share/nginx/html"));
  } finally {
    fs.rmSync(imageRoot, { recursive: true, force: true });
  }
}

main();
