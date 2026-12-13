"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const SITE_DIR = __dirname;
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
  let match = attrPattern.exec(rawAttributes);
  while (match !== null) {
    const name = match[1].toLowerCase();
    const value = match[2] ?? match[3] ?? match[4] ?? "";
    attrs[name] = value;
    match = attrPattern.exec(rawAttributes);
  }
  return attrs;
}

function createElement(tagName, attrs, documentState) {
  const listeners = Object.create(null);
  let hidden = Object.prototype.hasOwnProperty.call(attrs, "hidden");
  const element = {
    tagName: tagName.toUpperCase(),
    attrs,
    textContent: "",
    isConnected: true,
    get id() {
      return attrs.id ?? "";
    },
    get hidden() {
      return hidden;
    },
    set hidden(value) {
      hidden = Boolean(value);
      if (hidden) {
        attrs.hidden = "";
      } else {
        delete attrs.hidden;
      }
    },
    getAttribute(name) {
      const key = String(name).toLowerCase();
      return Object.prototype.hasOwnProperty.call(attrs, key) ? attrs[key] : null;
    },
    setAttribute(name, value) {
      const key = String(name).toLowerCase();
      attrs[key] = String(value);
      if (key === "hidden") {
        hidden = true;
      }
    },
    addEventListener(eventType, listener) {
      if (!Object.prototype.hasOwnProperty.call(listeners, eventType)) {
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

  const tagPattern = /<(\/?)([a-zA-Z][a-zA-Z0-9-]*)\b([^>]*)>/g;
  let lastIndex = 0;
  let match = tagPattern.exec(htmlSource);

  while (match !== null) {
    const textChunk = htmlSource.slice(lastIndex, match.index);
    if (textChunk.length > 0 && stack.length > 0) {
      for (const openElement of stack) {
        openElement.textContent += textChunk;
      }
    }

    const isClosing = match[1] === "/";
    const tagName = match[2].toLowerCase();
    const rawAttributes = match[3];
    const isSelfClosing = rawAttributes.trimEnd().endsWith("/") || VOID_TAGS.has(tagName);

    if (isClosing) {
      for (let index = stack.length - 1; index >= 0; index -= 1) {
        if (stack[index].tagName.toLowerCase() === tagName) {
          stack.splice(index);
          break;
        }
      }
    } else {
      const attrs = parseAttributes(rawAttributes);
      const element = createElement(tagName, attrs, documentState);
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
      if (!isSelfClosing) {
        stack.push(element);
      }
    }

    lastIndex = tagPattern.lastIndex;
    match = tagPattern.exec(htmlSource);
  }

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

function validateDomContract(indexHtml, appJs) {
  const { document, elements } = parseHtmlDocument(indexHtml);
  const windowStub = {
    setTimeout(callback) {
      return 1;
    },
    clearTimeout() {}
  };
  const context = vm.createContext({
    document,
    window: windowStub,
    navigator: {}
  });

  vm.runInContext(appJs, context, { filename: "site/app.js" });

  const modeTabs = document.querySelectorAll(".mode-tab");
  for (let index = 0; index < modeTabs.length; index += 1) {
    modeTabs[index].dispatchEvent("click");
    const panelId = modeTabs[index].getAttribute("aria-controls");
    const panel = document.getElementById(panelId);
    assert.equal(modeTabs[index].getAttribute("aria-selected"), "true");
    assert.equal(panel.hidden, false);
  }

  return elements;
}

function parseDockerfileCopySources(dockerfileSource) {
  const sources = [];
  const lines = dockerfileSource.split(/\r?\n/);

  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!/^COPY\s+/i.test(line)) {
      continue;
    }
    const tokens = line.split(/\s+/).slice(1);
    const paths = tokens.filter((token) => !token.startsWith("--"));
    assert(paths.length >= 2, "invalid COPY instruction in site/Dockerfile: " + line);
    for (const sourcePath of paths.slice(0, -1)) {
      sources.push(sourcePath);
    }
  }

  assert(sources.length > 0, "site/Dockerfile must contain at least one COPY instruction");
  return sources;
}

function validateDockerfileAndAssets(dockerfileSource, htmlElements) {
  const copySources = parseDockerfileCopySources(dockerfileSource);
  const copiedFiles = new Set();
  const copiedDirs = [];

  for (const sourcePath of copySources) {
    const resolved = path.resolve(SITE_DIR, sourcePath);
    assert(
      resolved.startsWith(SITE_DIR + path.sep),
      "COPY source escapes site directory: " + sourcePath
    );
    assert(fs.existsSync(resolved), "missing COPY source in site/Dockerfile: " + sourcePath);
    const stat = fs.statSync(resolved);
    if (stat.isDirectory()) {
      const entries = fs.readdirSync(resolved);
      assert(entries.length > 0, "COPY directory in site/Dockerfile is empty: " + sourcePath);
      const normalizedDir = sourcePath.replace(/\/+$/, "") + "/";
      copiedDirs.push(normalizedDir);
    } else {
      assert(stat.isFile(), "COPY source is neither file nor directory: " + sourcePath);
      copiedFiles.add(sourcePath.replace(/^\.\//, ""));
    }
  }

  const externalPattern = /^(?:https?:|\/\/|#|mailto:|data:)/i;
  for (const element of htmlElements) {
    for (const attrName of ["src", "href"]) {
      const rawRef = element.getAttribute(attrName);
      if (rawRef === null || rawRef.length === 0 || externalPattern.test(rawRef)) {
        continue;
      }
      const cleanRef = rawRef.split(/[?#]/)[0].replace(/^\.\//, "");
      const resolved = path.resolve(SITE_DIR, cleanRef);
      assert(
        resolved.startsWith(SITE_DIR + path.sep),
        "HTML asset reference escapes site directory: " + rawRef
      );
      assert(fs.existsSync(resolved), "missing HTML asset referenced in site/index.html: " + rawRef);
      const isCopied =
        copiedFiles.has(cleanRef) ||
        copiedDirs.some((dirPrefix) => cleanRef.startsWith(dirPrefix));
      assert(
        isCopied,
        "HTML asset is not copied by site/Dockerfile: " + cleanRef
      );
    }
  }
}

function main() {
  const indexHtml = fs.readFileSync(path.join(SITE_DIR, "index.html"), "utf8");
  const appJs = fs.readFileSync(path.join(SITE_DIR, "app.js"), "utf8");
  const dockerfile = fs.readFileSync(path.join(SITE_DIR, "Dockerfile"), "utf8");

  const htmlElements = validateDomContract(indexHtml, appJs);
  validateDockerfileAndAssets(dockerfile, htmlElements);
}

main();
