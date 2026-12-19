"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");

const PAGE_URL = new URL("https://lune.lorenzo.sh/index.html");
const SCRIPT_TIMEOUT_MS = 5000;
const VIEWPORT_HEIGHT = 600;
const HERO_HEIGHT = 900;
const SCROLL_STEP = 50;
const CHAPTER_HEIGHTS = [600, 6000];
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
      for (const handler of handlers.slice()) {
        handler(eventObject ?? {});
      }
    },
    focusCount: 0,
    focus() {
      element.focusCount += 1;
      documentState.activeElement = element;
    }
  };
  return element;
}

function parseHtmlDocument(htmlSource, partial = false) {
  assert(/<!doctype\s+html>/i.test(htmlSource), "missing HTML doctype");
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
      assert.equal(stack.pop()?.tagName, tagName.toUpperCase(), "mismatched closing tag: " + tagName);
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
    createElement(tagName) {
      return createElement(tagName, Object.create(null), documentState);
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

  if (!partial) assert.equal(stack.length, 0, "unclosed HTML tag: " + stack.at(-1)?.tagName);
  return { document, elements };
}

function validateLandmarks(document, elements) {
  for (const tagName of ["HEADER", "NAV", "MAIN", "FOOTER", "H1"]) {
    assert(
      elements.some((element) => element.tagName === tagName),
      "missing required landmark or heading: " + tagName
    );
  }
  assert.equal(
    document.querySelectorAll(".capabilities-grid").length,
    0,
    "legacy .capabilities-grid must be removed"
  );
  const chapters = document.querySelectorAll(".story-chapter");
  assert.equal(chapters.length, 4, "expected 4 scroll-driven narrative chapters");
  const navLinks = document.querySelectorAll(".chapter-nav-link");
  assert.equal(navLinks.length, 4, "expected 4 chapter navigation links");
}

function createScrollStub(chapterHeight) {
  const observers = [];
  let scrollTop = 0;

  function parseMargins(rootMargin) {
    const values = rootMargin.split(" ");
    assert.equal(values.length, 4, "expected four rootMargin values");
    return values.map((value) => {
      const match = /^(-?\d+)(px|%)$/.exec(value);
      assert(match, "invalid rootMargin value: " + value);
      return match[2] === "%" ? Number(match[1]) * VIEWPORT_HEIGHT / 100 : Number(match[1]);
    });
  }

  class IntersectionObserver {
    constructor(callback, { rootMargin, threshold }) {
      const [marginTop, , marginBottom] = parseMargins(rootMargin);
      this.callback = callback;
      this.rootTop = -marginTop;
      this.rootBottom = VIEWPORT_HEIGHT + marginBottom;
      this.threshold = threshold;
      this.targets = [];
      this.intersecting = new Map();
      observers.push(this);
    }

    observe(target) {
      this.targets.push(target);
    }

    unobserve(target) {
      this.targets = this.targets.filter((observed) => observed !== target);
      this.intersecting.delete(target);
    }
  }

  function deliver(chapters) {
    for (const observer of observers) {
      const entries = [];
      for (const target of observer.targets) {
        const top = HERO_HEIGHT + chapters.indexOf(target) * chapterHeight - scrollTop;
        const overlap = Math.min(top + chapterHeight, observer.rootBottom) - Math.max(top, observer.rootTop);
        const isIntersecting = overlap >= 0 && overlap / chapterHeight >= observer.threshold;
        if (observer.intersecting.get(target) !== isIntersecting) {
          observer.intersecting.set(target, isIntersecting);
          entries.push({ target, isIntersecting });
        }
      }
      if (entries.length > 0) {
        observer.callback(entries);
      }
    }
  }

  return {
    IntersectionObserver,
    scrollTo(chapters, position) {
      scrollTop = position;
      deliver(chapters);
    }
  };
}

function assertActiveChapter(navLinks, activeIndex) {
  for (let index = 0; index < navLinks.length; index += 1) {
    assert.equal(
      navLinks[index].getAttribute("aria-current") === "true",
      index === activeIndex,
      "chapter link " + index + " aria-current mismatch for active chapter " + activeIndex
    );
  }
}

function validateChapters(document, scroll, chapterHeight, usesFallback) {
  const chapters = document.querySelectorAll(".story-chapter");
  const navLinks = document.querySelectorAll(".chapter-nav-link");
  assert.equal(document.body.getAttribute("data-scroll-fallback"), usesFallback ? "true" : null);

  scroll.scrollTo(chapters, 0);
  assertActiveChapter(navLinks, 0);

  const start = HERO_HEIGHT - VIEWPORT_HEIGHT / 2 + SCROLL_STEP / 2;
  const end = start + chapters.length * chapterHeight;
  const positions = [];
  for (let position = start; position < end; position += SCROLL_STEP) {
    positions.push(position);
  }
  for (const position of [...positions, ...positions.toReversed()]) {
    scroll.scrollTo(chapters, position);
    const center = position + VIEWPORT_HEIGHT / 2 - HERO_HEIGHT;
    const activeIndex = Math.floor(center / chapterHeight);
    assertActiveChapter(navLinks, activeIndex);
    if (usesFallback) {
      assert.equal(
        chapters[activeIndex].getAttribute("data-visible"),
        "true",
        "chapter " + activeIndex + " stays hidden at the viewport center"
      );
    }
  }
}

function validateChapterLinks(document) {
  const navLinks = document.querySelectorAll(".chapter-nav-link");
  for (let index = navLinks.length - 1; index >= 0; index -= 1) {
    navLinks[index].dispatchEvent("click", {});
    assertActiveChapter(navLinks, index);
  }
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

function validateTabs(document) {
  const tabs = document.querySelectorAll(".mode-tab");
  assert(tabs.length > 1, "expected interactive mode tabs");
  const panels = tabs.map((tab) => {
    const panel = document.getElementById(tab.getAttribute("aria-controls"));
    assert.ok(panel, "mode tab must control an existing panel");
    return panel;
  });

  const initial = tabs.findIndex((tab) => tab.getAttribute("aria-selected") === "true");
  assert(initial >= 0, "expected a selected mode tab");
  assertModeState(tabs, panels, initial);

  for (let offset = 1; offset <= tabs.length; offset += 1) {
    const targetIndex = (initial + offset) % tabs.length;
    const focusBefore = tabs[targetIndex].focusCount;
    tabs[targetIndex].dispatchEvent("click", {});
    assertModeState(tabs, panels, targetIndex);
    assert.equal(tabs[targetIndex].focusCount, focusBefore, "click should not force focus()");
  }

  const last = tabs.length - 1;
  function press(from, key, to) {
    let prevented = false;
    const focusBefore = tabs[to].focusCount;
    tabs[from].dispatchEvent("keydown", {
      key,
      preventDefault() {
        prevented = true;
      }
    });
    assert(prevented, key + " must call preventDefault()");
    assertModeState(tabs, panels, to);
    assert.equal(tabs[to].focusCount, focusBefore + 1, key + " must focus target tab");
    assert.equal(document.activeElement, tabs[to]);
  }

  press(initial, "End", last);
  press(last, "Home", 0);
  for (let index = 0; index < tabs.length; index += 1) {
    press(index, "ArrowRight", (index + 1) % tabs.length);
  }
  press(0, "ArrowLeft", last);

  let tabPrevented = false;
  tabs[last].dispatchEvent("keydown", {
    key: "Tab",
    preventDefault() {
      tabPrevented = true;
    },
  });
  assert.equal(tabPrevented, false, "unhandled key must not call preventDefault()");
  assertModeState(tabs, panels, last);
}

function validateCopy(context, document) {
  const button = document.getElementById("copy-btn");
  const command = document.getElementById("install-cmd").textContent.trim();
  const status = document.getElementById("copy-status");
  const timers = new Set();
  context.window.setTimeout = (callback, delay) => {
    assert.equal(typeof callback, "function");
    assert(delay > 0);
    timers.add(callback);
    return callback;
  };
  context.window.clearTimeout = (timer) => assert(timers.delete(timer));

  let textarea = null;
  let selection = null;
  let fallbackCalls = 0;
  let fallbackSuccess = true;
  const create = document.createElement;
  document.createElement = (tag) => {
    assert.equal(tag, "textarea");
    const field = create(tag);
    field.style = {};
    field.select = () => {
      selection = field.value;
    };
    field.setSelectionRange = (start, end) => {
      selection = field.value.slice(start, end);
    };
    return field;
  };
  document.body.appendChild = (child) => {
    assert.equal(textarea, null);
    textarea = child;
    selection = null;
  };
  document.body.removeChild = (child) => {
    assert.equal(child, textarea);
    textarea = null;
  };
  document.execCommand = (action) => {
    assert.equal(action, "copy");
    assert.equal(document.activeElement, textarea);
    assert.equal(selection, command);
    fallbackCalls += 1;
    return fallbackSuccess;
  };

  button.focus();
  const clipboardCalls = [];
  const ClipboardPromise = vm.runInContext("Promise", context, { timeout: SCRIPT_TIMEOUT_MS });
  context.navigator.clipboard = {
    writeText(text) {
      clipboardCalls.push(text);
      return ClipboardPromise.resolve();
    }
  };
  context.clickCopy = () => button.dispatchEvent("click");
  function click(expectedLabel, expectedFallbackCalls) {
    vm.runInContext("clickCopy()", context, { timeout: SCRIPT_TIMEOUT_MS });
    assert.equal(fallbackCalls, expectedFallbackCalls);
    assert.equal(textarea, null);
    assert.equal(document.activeElement, button);
    assert.equal(button.textContent, expectedLabel);
    assert.equal(status.textContent, expectedLabel === "Copied"
      ? "Copied install command to clipboard."
      : "Select and copy the command manually.");
    assert.equal(timers.size, 1, "copy feedback must have one reset timer");
  }

  click("Copied", 0);
  assert.deepEqual(clipboardCalls, [command]);
  const [reset] = timers;
  timers.delete(reset);
  context.resetCopy = reset;
  vm.runInContext("resetCopy()", context, { timeout: SCRIPT_TIMEOUT_MS });
  assert.equal(button.textContent, "Copy");
  assert.equal(status.textContent, "");
  assert.equal(timers.size, 0);

  context.navigator.clipboard.writeText = () => ClipboardPromise.reject(new Error("clipboard denied"));
  click("Copied", 1);
  fallbackSuccess = false;
  click("Failed", 2);
  delete context.navigator.clipboard;
  fallbackSuccess = true;
  click("Copied", 3);
}

function stripCssComments(css) {
  let result = "";
  for (let index = 0; index < css.length; index += 1) {
    const ch = css[index];
    if (ch === "/" && css[index + 1] === "*") {
      const end = css.indexOf("*/", index + 2);
      result += " ";
      index = end + 1;
    } else if (ch === "'" || ch === '"') {
      const quote = ch;
      result += ch;
      index += 1;
      for (; index < css.length; index += 1) {
        result += css[index];
        if (css[index] === "\\") {
          index += 1;
          if (index < css.length) result += css[index];
        } else if (css[index] === quote) {
          break;
        }
      }
    } else {
      result += ch;
    }
  }
  return result;
}

function parseCssBlocks(source) {
  const blocks = [];
  let start = 0;
  for (let index = 0; index < source.length; index += 1) {
    const ch = source[index];
    if (ch === "'" || ch === '"') {
      const quote = ch;
      index += 1;
      for (; index < source.length && source[index] !== quote; index += 1) {
        if (source[index] === "\\") index += 1;
      }
    } else if (ch === ";") {
      start = index + 1;
    } else if (ch === "{") {
      const prelude = source.slice(start, index).trim();
      const bodyStart = index + 1;
      let depth = 1;
      for (index += 1; index < source.length && depth > 0; index += 1) {
        const inner = source[index];
        if (inner === "'" || inner === '"') {
          const quote = inner;
          index += 1;
          for (; index < source.length && source[index] !== quote; index += 1) {
            if (source[index] === "\\") index += 1;
          }
        } else if (inner === "{") {
          depth += 1;
        } else if (inner === "}") {
          depth -= 1;
          if (depth === 0) {
            blocks.push({ prelude, body: source.slice(bodyStart, index) });
            start = index + 1;
            break;
          }
        }
      }
    }
  }
  return blocks;
}

function assertFullOpacity(body, context) {
  const opacityPattern = /(?:^|[;{])\s*opacity\s*:\s*([^;!}]+)/gi;
  let match;
  while ((match = opacityPattern.exec(body)) !== null) {
    const raw = match[1].trim();
    let numeric = Number.NaN;
    if (/^[+-]?(?:\d+\.?\d*|\.\d+)%$/.test(raw)) {
      numeric = Number(raw.slice(0, -1)) / 100;
    } else if (/^[+-]?(?:\d+\.?\d*|\.\d+)$/.test(raw)) {
      numeric = Number(raw);
    }
    assert(
      Number.isFinite(numeric) && numeric >= 1,
      "chapter reveal opacity must not be below 1 in " + context + ": " + raw
    );
  }
}

function collectCssRules(source, keyframes, styleRules) {
  for (const block of parseCssBlocks(source)) {
    const keyframeMatch = /^@(?:-webkit-)?keyframes\s+(?:"([^"]+)"|'([^']+)'|([^\s{]+))$/i.exec(block.prelude);
    if (keyframeMatch) {
      const name = keyframeMatch[1] ?? keyframeMatch[2] ?? keyframeMatch[3];
      keyframes.set(name, block.body);
    } else if (/^@(?:media|supports|layer|container|document)\b/i.test(block.prelude)) {
      collectCssRules(block.body, keyframes, styleRules);
    } else if (!block.prelude.startsWith("@")) {
      styleRules.push(block);
    }
  }
}

function validateChapterRevealOpacity(css) {
  const stripped = stripCssComments(css);
  const keyframes = new Map();
  const styleRules = [];
  collectCssRules(stripped, keyframes, styleRules);

  const checkedKeyframes = new Set(["chapter-copy-enter", "chapter-stage-enter"]);
  const fallbackChapterPattern =
    /body\s*\[\s*data-scroll-fallback\s*=\s*(?:"true"|'true'|true)\s*\][^,]*(?:\.story-chapter|\.chapter-copy|\.chapter-stage)/i;

  for (const rule of styleRules) {
    if (fallbackChapterPattern.test(rule.prelude)) {
      assertFullOpacity(rule.body, rule.prelude);
    }
    const hasViewTimeline = /(?:^|;)\s*animation-timeline\s*:\s*[^;]*\bview\s*\(/i.test(rule.body);
    const hasBothFillMode =
      /(?:^|;)\s*animation-fill-mode\s*:\s*[^;]*\bboth\b/i.test(rule.body) ||
      /(?:^|;)\s*animation\s*:\s*[^;]*\bboth\b/i.test(rule.body);
    if (hasViewTimeline && hasBothFillMode) {
      const animationPattern = /(?:^|;)\s*animation(?:-name)?\s*:\s*([^;!]+)/gi;
      let match;
      while ((match = animationPattern.exec(rule.body)) !== null) {
        for (const token of match[1].split(/[\s,]+/)) {
          const clean = token.replace(/^["']|["']$/g, "");
          if (keyframes.has(clean)) {
            checkedKeyframes.add(clean);
          }
        }
      }
    }
  }

  for (const name of checkedKeyframes) {
    if (keyframes.has(name)) {
      assertFullOpacity(keyframes.get(name), "@keyframes " + name);
    }
  }
}

function validateCss(root) {
  const css = fs.readFileSync(siteFile(root, "/styles.css"), "utf8");
  assert(css.trim(), "empty styles.css");
  const tokens = /\/\*|["'{}]|\burl\(/gi;
  const urlArgument = /\s*(?:"([^"]*)"|'([^']*)'|([^)\s"']*))\s*\)/y;
  let depth = 0;
  let match;
  while ((match = tokens.exec(css)) !== null) {
    const token = match[0];
    if (token === "/*") {
      const end = css.indexOf("*/", tokens.lastIndex);
      assert(end >= 0, "unclosed comment in styles.css");
      tokens.lastIndex = end + 2;
    } else if (token === "'" || token === '"') {
      let end = tokens.lastIndex;
      for (; end < css.length && css[end] !== token; end += 1) {
        if (css[end] === "\\") end += 1;
      }
      assert(end < css.length, "unclosed string in styles.css");
      tokens.lastIndex = end + 1;
    } else if (token === "{") {
      depth += 1;
    } else if (token === "}") {
      assert(depth > 0, "unexpected closing brace in styles.css");
      depth -= 1;
    } else {
      urlArgument.lastIndex = tokens.lastIndex;
      const argument = urlArgument.exec(css);
      assert(argument, "invalid CSS url()");
      tokens.lastIndex = urlArgument.lastIndex;
      const target = (argument[1] ?? argument[2] ?? argument[3]).trim();
      assert(target, "empty CSS url()");
      if (target.startsWith("#")) continue;
      const url = new URL(target, PAGE_URL);
      if (url.origin === PAGE_URL.origin) siteFile(root, url.pathname);
    }
  }
  assert.equal(depth, 0, "unclosed brace in styles.css");
  validateChapterRevealOpacity(css);
}

function siteFile(root, pathname) {
  const asset = path.join(root, decodeURIComponent(pathname));
  const stat = fs.statSync(asset, { throwIfNoEntry: false });
  assert(stat?.isFile(), "missing site file: " + pathname);
  assert(stat.size > 0, "empty site file: " + pathname);
  const file = fs.realpathSync(asset);
  assert(file.startsWith(root + path.sep), "asset outside the site: " + pathname);
  return file;
}

function validateReferences(root, document, elements, appFile) {
  const base = elements.find((element) => element.tagName === "BASE" && element.getAttribute("href") !== null);
  const baseUrl = base ? new URL(base.getAttribute("href"), PAGE_URL) : PAGE_URL;
  let appScript;
  for (const element of elements) {
    if (element === base) continue;
    const srcset = element.getAttribute("srcset");
    if (srcset !== null) {
      assert(srcset.trim().length > 0, "empty srcset on " + element.tagName);
      for (const candidate of srcset.split(",")) {
        const entry = candidate.trim().split(/\s+/)[0];
        assert(entry, "invalid srcset entry on " + element.tagName);
        const url = new URL(entry, baseUrl);
        if (url.origin === PAGE_URL.origin) {
          siteFile(root, url.pathname);
        }
      }
    }
    for (const attrName of ["src", "href"]) {
      const reference = element.getAttribute(attrName);
      if (reference === null) continue;
      assert(reference.trim().length > 0, "empty " + attrName + " on " + element.tagName);
      const url = new URL(reference, baseUrl);
      if (url.origin !== PAGE_URL.origin) continue;
      const file = siteFile(root, url.pathname.endsWith("/") ? url.pathname + "index.html" : url.pathname);
      if (attrName === "href" && url.hash && (url.pathname === "/" || url.pathname === PAGE_URL.pathname)) {
        const id = decodeURIComponent(url.hash.slice(1));
        assert(id.toLowerCase() === "top" || document.getElementById(id), "broken fragment: " + reference);
      }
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
  assert(document.body, "missing document body");
  validateLandmarks(document, elements);
  validateCss(root);
  const appFile = siteFile(root, "/app.js");
  const appScript = validateReferences(root, document, elements, appFile);
  const deferred = appScript.getAttribute("defer") !== null ||
    appScript.getAttribute("type")?.trim().toLowerCase() === "module";
  const runsWithWholeDocument = deferred && appScript.getAttribute("async") === null;
  const appSource = fs.readFileSync(appFile, "utf8");

  function startApp(windowStub) {
    const appDocument = runsWithWholeDocument
      ? parseHtmlDocument(html).document
      : parseHtmlDocument(html.slice(0, appScript.startOffset), true).document;
    const context = vm.createContext({
      document: appDocument,
      window: windowStub,
      navigator: {}
    }, { microtaskMode: "afterEvaluate" });
    vm.runInContext(appSource, context, { filename: "site/app.js", timeout: SCRIPT_TIMEOUT_MS });
    return {
      context,
      document: appDocument,
      run(check) {
        context.check = check;
        vm.runInContext("check()", context, { timeout: SCRIPT_TIMEOUT_MS });
      }
    };
  }

  const app = startApp({});
  assert.equal(app.document.body.getAttribute("data-scroll-fallback"), null, "chapters must stay visible without an observer");
  app.run(() => validateTabs(app.document));
  app.run(() => validateChapterLinks(app.document));
  validateCopy(app.context, app.document);

  for (const chapterHeight of CHAPTER_HEIGHTS) {
    for (const usesFallback of [true, false]) {
      const scroll = createScrollStub(chapterHeight);
      const scrollApp = startApp({
        CSS: { supports: () => !usesFallback },
        IntersectionObserver: scroll.IntersectionObserver
      });
      scrollApp.run(() => validateChapters(scrollApp.document, scroll, chapterHeight, usesFallback));
    }
  }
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
