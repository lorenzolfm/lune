"use strict";

const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");

const PAGE_URL = new URL("https://lune.lorenzo.sh/index.html");
const SCRIPT_TIMEOUT_MS = 5000;
const VIEWPORTS = [
  { width: 641, height: 600 },
  { width: 768, height: 1024 },
  { width: 1280, height: 560 },
  { width: 1440, height: 900 }
];
const STILL_VIEWPORTS = [
  { width: 320, height: 568 },
  { width: 360, height: 740 },
  { width: 640, height: 360 },
  { width: 640, height: 600 },
  { width: 844, height: 390 },
  { width: 1280, height: 559 }
];
const ALL_VIEWPORTS = [...VIEWPORTS, ...STILL_VIEWPORTS];
const SECTION_HEIGHT = 3000;
const SCROLL_STEP = 60;
const MIN_TEXT_CONTRAST = 4.5;
const MIN_NON_TEXT_CONTRAST = 3;
const SCENE_FILLS = ["#000000", "#ffffff", "#fbeecb", "#ffc45e", "#8fb9bf", "#20283b", "#081c2d", "#04101e", "#030d18"];
const SCRIM_SELECTORS = [
  ".hero .copy",
  ".issue .copy",
  ".issue .typed",
  ".window .copy",
  ".flow .stage>h2",
  ".flow #steps",
  ".morning .copy"
];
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

function createStyle() {
  const values = new Map();
  const write = (name, value) => {
    const text = String(value);
    assert(!/NaN|undefined|null|Infinity/.test(text), "invalid inline style " + name + ": " + text);
    values.set(name, text);
  };
  return new Proxy({}, {
    get(_, name) {
      if (name === "setProperty") return write;
      if (name === "removeProperty") return (prop) => {
        const previous = values.get(prop) ?? "";
        values.delete(prop);
        return previous;
      };
      if (name === "length") return values.size;
      if (name === "written") return values;
      return values.get(name) ?? "";
    },
    set(_, name, value) {
      write(name, value);
      return true;
    }
  });
}

function createListeners() {
  const listeners = new Map();
  const bound = (eventType) => listeners.get(eventType) ?? [];
  return {
    add(eventType, listener, { signal } = {}) {
      if (signal?.aborted) return;
      listeners.set(eventType, [...bound(eventType), listener]);
      signal?.addEventListener("abort", () => {
        listeners.set(eventType, bound(eventType).filter((other) => other !== listener));
      });
    },
    dispatch(eventType, eventObject = {}) {
      for (const listener of bound(eventType)) listener(eventObject);
    },
    count: (eventType) => bound(eventType).length
  };
}

function createElement(tagName, attrs, parent, page) {
  const listeners = createListeners();
  const classes = new Set((attrs.class ?? "").split(/\s+/).filter(Boolean));
  const element = {
    tagName: tagName.toUpperCase(),
    parentElement: parent,
    children: [],
    ownText: "",
    textContent: "",
    style: createStyle(),
    dataset: Object.fromEntries(Object.entries(attrs)
      .filter(([name]) => name.startsWith("data-"))
      .map(([name, value]) => [name.slice(5).replace(/-([a-z])/g, (_, letter) => letter.toUpperCase()), value])),
    classList: {
      contains: (name) => classes.has(name),
      add: (...names) => names.forEach((name) => classes.add(name)),
      remove: (...names) => names.forEach((name) => classes.delete(name)),
      toggle(name, force) {
        const on = force ?? !classes.has(name);
        if (on) classes.add(name); else classes.delete(name);
        return on;
      }
    },
    get id() {
      return attrs.id ?? "";
    },
    getAttribute: (name) => attrs[String(name).toLowerCase()] ?? null,
    setAttribute(name, value) {
      attrs[String(name).toLowerCase()] = String(value);
    },
    removeAttribute(name) {
      const key = String(name).toLowerCase();
      if (key === "style") element.style.written.clear();
      delete attrs[key];
    },
    addEventListener: listeners.add,
    dispatchEvent: listeners.dispatch,
    closest(selector) {
      let node = element;
      while (node && !matchesSelector(node, selector, "")) node = node.parentElement;
      return node;
    },
    querySelector: (selector) => page.select(selector, element)[0] ?? null,
    querySelectorAll: (selector) => page.select(selector, element),
    getBoundingClientRect: () => page.rect(element),
    get offsetTop() {
      return page.readLayout(0);
    },
    get offsetParent() {
      return page.readLayout(parent);
    },
    get offsetWidth() {
      return page.rect(element).width;
    },
    get offsetHeight() {
      return page.rect(element).height;
    },
    get clientWidth() {
      return page.rect(element).width;
    },
    get clientHeight() {
      return page.rect(element).height;
    }
  };
  parent?.children.push(element);
  return element;
}

function parseHtmlDocument(htmlSource) {
  assert(/<!doctype\s+html>/i.test(htmlSource), "missing HTML doctype");
  const elements = [];
  const elementsById = new Map();
  const stack = [];
  const page = {
    readLayout: (value) => value,
    rect: () => ({ left: 0, top: 0, width: 400, height: 200 }),
    select: (selector, scope) => elements.filter((element) =>
      element !== scope && (!scope || hasAncestor(element, scope)) &&
      selector.split(",").some((part) => matchesSelector(element, part.trim(), "")))
  };

  const tagPattern = /<!--[\s\S]*?(?:-->|$)|<(\/?)([a-zA-Z][a-zA-Z0-9-]*)\b((?:"[^"]*"|'[^']*'|[^>"'])*)>/g;
  let lastIndex = 0;
  let match;

  while ((match = tagPattern.exec(htmlSource)) !== null) {
    const textChunk = htmlSource.slice(lastIndex, match.index);
    if (textChunk.length > 0 && stack.length > 0) {
      stack.at(-1).ownText += textChunk;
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
    const isSvg = tagName === "svg" || stack.some((element) => element.tagName === "SVG");
    const selfCloses = isSvg && match[3].endsWith("/");
    if (!isClosing && !isSvg && RAW_TEXT_TAGS.has(tagName)) {
      const closingTag = new RegExp("</" + tagName + "\\s*>", "ig");
      closingTag.lastIndex = lastIndex;
      const closing = closingTag.exec(htmlSource);
      assert(closing, "missing closing tag for " + tagName);
      tagPattern.lastIndex = closing.index;
    }

    if (isClosing) {
      assert.equal(stack.pop()?.tagName, tagName.toUpperCase(), "mismatched closing tag: " + tagName);
    } else {
      const attrs = parseAttributes(match[3]);
      const element = createElement(tagName, attrs, stack.at(-1) ?? null, page);
      elements.push(element);
      if (element.id.length > 0) {
        assert(!elementsById.has(element.id), "duplicate element id in site/index.html: " + element.id);
        elementsById.set(element.id, element);
      }
      if (!selfCloses && !VOID_TAGS.has(tagName)) {
        stack.push(element);
      }
    }
  }
  assert.equal(stack.length, 0, "unclosed HTML tag: " + stack.at(-1)?.tagName);

  const document = {
    documentElement: elements.find((element) => element.tagName === "HTML"),
    body: elements.find((element) => element.tagName === "BODY"),
    fonts: { ready: Promise.resolve() },
    getElementById: (id) => elementsById.get(id) ?? null,
    querySelector: (selector) => page.select(selector)[0] ?? null,
    querySelectorAll: (selector) => page.select(selector)
  };
  return { document, elements, page };
}

function hasAncestor(element, ancestor) {
  for (let parent = element.parentElement; parent; parent = parent.parentElement) {
    if (parent === ancestor) return true;
  }
  return false;
}

function isHiddenFromReaders(element) {
  for (let node = element; node; node = node.parentElement) {
    if (node.getAttribute("aria-hidden") === "true") return true;
  }
  return false;
}

const SIMPLE_SELECTOR = /\*|::?[\w-]+(?:\([^)]*\))?|[#.]?[a-zA-Z][\w-]*|\[[\w-]+\]/g;

function matchesCompound(element, compound, state, pseudo = "") {
  assert(compound && compound !== ">", "invalid selector compound in site validator: " + compound);
  const parts = compound.match(SIMPLE_SELECTOR) ?? [];
  assert.equal(parts.join(""), compound, "unsupported selector in site validator: " + compound);
  const pseudoElements = parts.filter((part) => part.startsWith("::"));
  assert(pseudoElements.length <= 1, "multiple pseudo-elements in selector: " + compound);
  const pseudoElement = pseudoElements[0];
  if (pseudo === "") {
    if (pseudoElement) return false;
  } else if (pseudoElement !== "::" + pseudo) {
    return false;
  }
  return parts.every((part) => {
    if (part === "*") return true;
    if (part === ":root") return element.tagName === "HTML";
    if (part.startsWith("::")) return true;
    if (part.startsWith(":not(")) return !matchesCompound(element, part.slice(5, -1), state);
    if (part.startsWith(":")) return state !== "" && part.startsWith(":" + state);
    if (part.startsWith("#")) return element.id === part.slice(1);
    if (part.startsWith(".")) return element.classList.contains(part.slice(1));
    if (part.startsWith("[")) return element.getAttribute(part.slice(1, -1)) !== null;
    return element.tagName === part.toUpperCase();
  });
}

function matchesTokens(element, tokens, index) {
  if (index < 0) return true;
  if (!element) return false;
  const direct = tokens[index] === ">";
  const targetIndex = direct ? index - 1 : index;
  assert(targetIndex >= 0, "dangling combinator in site validator selector");
  const target = tokens[targetIndex];
  if (direct) {
    return matchesCompound(element, target, "") && matchesTokens(element.parentElement, tokens, targetIndex - 1);
  }
  for (let ancestor = element; ancestor; ancestor = ancestor.parentElement) {
    if (matchesCompound(ancestor, target, "") && matchesTokens(ancestor.parentElement, tokens, targetIndex - 1)) {
      return true;
    }
  }
  return false;
}

function matchesSelector(element, selector, state, pseudo = "") {
  const tokens = selector.replace(/\s*>\s*/g, " > ").trim().split(/\s+/);
  assert(tokens.length > 0 && tokens[0] !== ">" && tokens.at(-1) !== ">", "malformed selector in site validator: " + selector);
  if (!matchesCompound(element, tokens.at(-1), state, pseudo)) return false;
  return matchesTokens(element.parentElement, tokens, tokens.length - 2);
}

function specificity(selector) {
  const weights = [0, 0, 0];
  for (const part of selector.replace(/:not\(([^)]*)\)/g, "$1").match(SIMPLE_SELECTOR) ?? []) {
    if (part === "*") continue;
    weights[part.startsWith("#") ? 0 : !part.startsWith("::") && /^[.:[]/.test(part) ? 1 : 2] += 1;
  }
  return weights[0] * 10000 + weights[1] * 100 + weights[2];
}

function validateLandmarks(document, elements) {
  const html = document.documentElement;
  assert(html?.getAttribute("lang"), "missing page language");
  for (const tagName of ["HEADER", "NAV", "MAIN", "FOOTER", "H1", "TITLE"]) {
    assert(
      elements.some((element) => element.tagName === tagName),
      "missing required landmark or heading: " + tagName
    );
  }
  for (const tagName of ["MAIN", "H1"]) {
    assert.equal(elements.filter((element) => element.tagName === tagName).length, 1, "expected one " + tagName);
  }
  const headings = elements.filter((element) => /^H[1-6]$/.test(element.tagName) && !isHiddenFromReaders(element));
  let level = 0;
  for (const heading of headings) {
    const next = Number(heading.tagName[1]);
    assert(next <= level + 1, "heading level skipped before: " + heading.textContent.trim());
    level = next;
  }
  const main = elements.find((element) => element.tagName === "MAIN");
  const firstLink = elements.find((element) => ["A", "BUTTON"].includes(element.tagName));
  assert.equal(firstLink.getAttribute("href"), "#" + main.id, "the first control must skip to the content");
  assert.equal(main.getAttribute("tabindex"), "-1", "the skip link's target must take focus");
  for (const element of elements) {
    if (element.tagName === "IMG") {
      assert(element.getAttribute("alt") !== null, "image without alt: " + element.getAttribute("src"));
      for (const size of ["width", "height"]) {
        assert(Number(element.getAttribute(size)) > 0, "image without " + size + ": " + element.getAttribute("src"));
      }
    }
    if (["A", "BUTTON"].includes(element.tagName)) {
      assert(!isHiddenFromReaders(element), "focusable control inside aria-hidden: " + element.textContent);
      assert(element.textContent.trim() || element.getAttribute("aria-label"), "control without a name");
    }
    const labelled = element.getAttribute("aria-labelledby");
    if (labelled !== null) assert(document.getElementById(labelled), "broken aria-labelledby: " + labelled);
  }
}

function parseCssDeclaration(statement) {
  const colon = statement.indexOf(":");
  if (colon < 0) return null;
  const property = statement.slice(0, colon).trim();
  return {
    property: property.startsWith("--") ? property : property.toLowerCase(),
    value: statement.slice(colon + 1).trim()
  };
}

function parseCss(css) {
  const tokens = /\/\*|["'{};]|\burl\(/gi;
  const urlArgument = /\s*(?:"([^"]*)"|'([^']*)'|([^)\s"']*))\s*\)/y;
  const blocks = [];
  const open = [];
  const urls = [];
  let statement = "";
  let statementStart = 0;
  let match;

  function endStatement(end) {
    const text = (statement + css.slice(statementStart, end)).replace(/\s+/g, " ").trim();
    statement = "";
    statementStart = end + 1;
    return text;
  }

  function declare(text) {
    const declaration = parseCssDeclaration(text);
    if (declaration && open.length > 0) open[open.length - 1].declarations.push(declaration);
  }

  while ((match = tokens.exec(css)) !== null) {
    const token = match[0];
    if (token === "/*") {
      const end = css.indexOf("*/", tokens.lastIndex);
      assert(end >= 0, "unclosed comment in styles.css");
      tokens.lastIndex = end + 2;
      statement += css.slice(statementStart, match.index) + " ";
      statementStart = tokens.lastIndex;
    } else if (token === "'" || token === '"') {
      let end = tokens.lastIndex;
      for (; end < css.length && css[end] !== token; end += 1) {
        if (css[end] === "\\") end += 1;
      }
      assert(end < css.length, "unclosed string in styles.css");
      tokens.lastIndex = end + 1;
    } else if (token === "{") {
      const block = {
        prelude: endStatement(match.index),
        ancestors: open.map((ancestor) => ancestor.prelude),
        declarations: []
      };
      blocks.push(block);
      open.push(block);
    } else if (token === ";") {
      declare(endStatement(match.index));
    } else if (token === "}") {
      assert(open.length > 0, "unexpected closing brace in styles.css");
      declare(endStatement(match.index));
      open.pop();
    } else {
      urlArgument.lastIndex = tokens.lastIndex;
      const argument = urlArgument.exec(css);
      assert(argument, "invalid CSS url()");
      tokens.lastIndex = urlArgument.lastIndex;
      const target = (argument[1] ?? argument[2] ?? argument[3]).trim();
      assert(target, "empty CSS url()");
      urls.push(target);
    }
  }
  assert.equal(open.length, 0, "unclosed brace in styles.css");
  return { blocks, urls };
}

function parseCssColor(rawValue) {
  const value = rawValue.trim();
  const hexMatch = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(value);
  if (hexMatch) {
    const hex = hexMatch[1];
    if (hex.length === 3) {
      return {
        r: parseInt(hex[0] + hex[0], 16),
        g: parseInt(hex[1] + hex[1], 16),
        b: parseInt(hex[2] + hex[2], 16),
        a: 1
      };
    }
    return {
      r: parseInt(hex.slice(0, 2), 16),
      g: parseInt(hex.slice(2, 4), 16),
      b: parseInt(hex.slice(4, 6), 16),
      a: 1
    };
  }
  const rgbaMatch = /^rgba?\(\s*([0-9.]+)[\s,]+([0-9.]+)[\s,]+([0-9.]+)(?:\s*[,/]\s*([0-9.]+))?\s*\)$/i.exec(value);
  if (rgbaMatch) {
    const r = Number(rgbaMatch[1]);
    const g = Number(rgbaMatch[2]);
    const b = Number(rgbaMatch[3]);
    const a = rgbaMatch[4] === undefined ? 1 : Number(rgbaMatch[4]);
    assert(
      Number.isFinite(r) && Number.isFinite(g) && Number.isFinite(b) && Number.isFinite(a) &&
      r >= 0 && r <= 255 && g >= 0 && g <= 255 && b >= 0 && b <= 255 && a >= 0 && a <= 1,
      "out-of-range CSS color: " + rawValue
    );
    return { r, g, b, a };
  }
  assert.fail("unsupported CSS color format: " + rawValue);
}

function compositeOver(foreground, background) {
  assert.equal(background.a, 1, "expected opaque background surface color");
  const alpha = foreground.a;
  return {
    r: foreground.r * alpha + background.r * (1 - alpha),
    g: foreground.g * alpha + background.g * (1 - alpha),
    b: foreground.b * alpha + background.b * (1 - alpha),
    a: 1
  };
}

function relativeLuminance(color) {
  const channels = [color.r, color.g, color.b].map((channel) => {
    const srgb = channel / 255;
    return srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2];
}

function contrastRatio(first, second) {
  const l1 = relativeLuminance(first);
  const l2 = relativeLuminance(second);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

function mediaApplies(ancestors, viewport, { forcedColors = false } = {}) {
  return ancestors.every((ancestor) => ancestor.replace(/^@media ?/, "").split(" and ").every((feature) => {
    if (/^\(forced-colors:\s*active\)$/.test(feature)) return forcedColors;
    const query = /^\((min|max)-(width|height): ?(\d+)px\)$/.exec(feature);
    assert(query, "unsupported at-rule in site validator: " + ancestor);
    const [, bound, axis, limit] = query;
    return bound === "min" ? viewport[axis] >= Number(limit) : viewport[axis] <= Number(limit);
  }));
}

function screenMatches(query, viewport, reducedMotion) {
  return query.split(", ").some((alternative) => alternative.split(" and ").every((feature) => {
    if (feature === "(prefers-reduced-motion: reduce)") return reducedMotion;
    if (feature === "(orientation: landscape)") return viewport.width > viewport.height;
    return mediaApplies([feature], viewport);
  }));
}

function createCascade(blocks, viewport, state, options = {}) {
  const rules = [];
  const tokens = new Map();
  for (const { prelude, ancestors, declarations } of blocks) {
    if (prelude.startsWith("@") || !mediaApplies(ancestors, viewport, options)) continue;
    for (const selector of prelude.split(",").map((part) => part.trim())) {
      rules.push({ selector, weight: specificity(selector), declarations });
    }
    for (const { property, value } of declarations) {
      if (!property.startsWith("--")) continue;
      assert.equal(prelude, ":root", property + " is set outside :root");
      tokens.set(property, value);
    }
  }
  rules.sort((first, second) => first.weight - second.weight);

  const resolve = (value) => value.replace(/var\(\s*(--[\w-]+)\s*\)/g, (_, token) => {
    assert(tokens.has(token), "undefined CSS variable: " + token);
    return resolve(tokens.get(token));
  });
  for (const { declarations } of rules) {
    for (const { value } of declarations) resolve(value);
  }

  const declaration = (element, properties, pseudo = "") => {
    let found = null;
    for (const { selector, declarations } of rules) {
      const wanted = declarations.filter(({ property }) => properties.includes(property));
      if (wanted.length > 0 && matchesSelector(element, selector, state, pseudo)) {
        const winning = wanted.at(-1);
        found = { property: winning.property, value: resolve(winning.value) };
      }
    }
    return found;
  };
  const read = (element, properties, pseudo = "") => declaration(element, properties, pseudo)?.value ?? null;
  read.declaration = declaration;
  read.resolve = resolve;
  return read;
}

function textColor(read, element) {
  for (let node = element; node; node = node.parentElement) {
    const value = read(node, ["color"]);
    if (value !== null && value !== "inherit") return parseCssColor(value);
  }
  assert.fail("no text color set for " + element.tagName);
}

function backdropLayer(read, node) {
  const value = read(node, ["background", "background-color"]);
  if (value !== null && value !== "none") return parseCssColor(value);
  if (node.tagName === "HEADER") {
    const content = read(node, ["content"], "before");
    const display = read(node, ["display"], "before");
    const visibility = read(node, ["visibility"], "before");
    const opacity = Number(read(node, ["opacity"], "before") ?? 1);
    const beforeBg = read(node, ["background", "background-color"], "before");
    if (
      content !== null && content !== "none" && content !== "normal" &&
      display !== "none" && visibility !== "hidden" &&
      Number.isFinite(opacity) && opacity > 0 &&
      beforeBg !== null && beforeBg !== "none"
    ) {
      const color = parseCssColor(beforeBg);
      return { ...color, a: color.a * opacity };
    }
  }
  return null;
}

function isOverScene(element, live) {
  return Boolean(element.closest("header") || element.closest(".hero") || (live && element.closest(".pin")));
}

function compositeLayers(layers, base) {
  let color = base;
  for (let index = layers.length - 1; index >= 0; index -= 1) {
    color = compositeOver(layers[index], color);
  }
  return color;
}

function surfaceColors(read, element, { live = false, baseColors = null } = {}) {
  const layers = [];
  for (let node = element; node; node = node.parentElement) {
    if ((node.tagName === "BODY" || node.tagName === "HTML") && (baseColors !== null || isOverScene(element, live))) {
      break;
    }
    const layer = backdropLayer(read, node);
    if (layer === null) continue;
    if (layer.a === 1) return [compositeLayers(layers, layer)];
    if (layer.a > 0) layers.push(layer);
  }
  const bases = baseColors ?? (isOverScene(element, live) ? SCENE_FILLS.map(parseCssColor) : null);
  assert(bases && bases.length > 0, "no background set behind " + element.tagName);
  return bases.map((base) => compositeLayers(layers, base));
}

function assertContrast(first, second, minimum, what) {
  const ratio = contrastRatio(first, second);
  assert(ratio >= minimum, what + " contrast " + ratio.toFixed(2) + ":1 is below " + minimum + ":1");
}

function assertSurfaceContrast(foreground, surfaces, minimum, what) {
  for (const surface of surfaces) {
    assertContrast(foreground, surface, minimum, what);
  }
}

function topSurfaceColor(read, element) {
  const background = read(element, ["background", "background-color"]);
  const gradientStop = /^linear-gradient\(\s*(#[0-9a-f]{3,6}|rgba?\([^)]+\))/i.exec(background ?? "");
  if (gradientStop) return parseCssColor(gradientStop[1]);
  const surfaces = surfaceColors(read, element);
  assert.equal(surfaces.length, 1, "expected single opaque surface for skip link check: " + element.tagName);
  return surfaces[0];
}

function skipSurfaces(elements, read, selectors) {
  return selectors.map((selector) => {
    const matched = elements.filter((element) => matchesSelector(element, selector, ""));
    assert(matched.length > 0, "missing expected surface for skip link check: " + selector);
    return [selector, topSurfaceColor(read, matched[0])];
  });
}

function validateContrast(blocks, elements) {
  const readable = elements.filter((element) => element.ownText.trim() && !isHiddenFromReaders(element) &&
    hasAncestor(element, elements.find((candidate) => candidate.tagName === "BODY")) && element.tagName !== "SCRIPT");
  const controls = elements.filter((element) => ["A", "BUTTON"].includes(element.tagName));
  const header = elements.find((element) => element.tagName === "HEADER");
  const root = elements.find((element) => element.tagName === "HTML");
  const modes = [
    { live: false, lightsky: false, label: "static" },
    { live: true, lightsky: false, label: "live night" },
    { live: true, lightsky: true, label: "live lightsky" }
  ];
  assert(readable.length > 0 && controls.length > 0, "expected text and controls to check");
  assert(controls.some((element) => element.classList.contains("skip")), "expected a skip link to check");
  try {
    for (const viewport of ALL_VIEWPORTS) {
      root.classList.remove("live", "lightsky");
      const focusRead = createCascade(blocks, viewport, "focus");
      const skipDarkSurfaces = skipSurfaces(elements, focusRead, [
        "html", ".k0", ".k1", ".k2", ".issue .stage", ".window .stage", ".flow .stage", ".install", "footer"
      ]);
      const skipLightSurfaces = skipSurfaces(elements, focusRead, [".k3", ".k4", ".day"]);
      const skipStaticLightSurfaces = skipSurfaces(elements, focusRead, [".morning .stage", ".day"]);
      for (const mode of modes) {
        root.classList.toggle("live", mode.live);
        root.classList.toggle("lightsky", mode.lightsky);
        for (const state of ["", "hover"]) {
          const read = createCascade(blocks, viewport, state);
          for (const element of readable) {
            assertSurfaceContrast(
              textColor(read, element),
              surfaceColors(read, element, { live: mode.live }),
              MIN_TEXT_CONTRAST,
              "text \"" + element.ownText.trim().slice(0, 40) + "\" at " + viewport.width + "px " + mode.label + " " + state
            );
          }
          for (const button of controls.filter((element) => element.tagName === "BUTTON")) {
            const buttonSurfaces = surfaceColors(read, button, { live: mode.live });
            const parentSurfaces = surfaceColors(read, button.parentElement, { live: mode.live });
            for (const buttonSurface of buttonSurfaces) {
              assertSurfaceContrast(buttonSurface, parentSurfaces, MIN_NON_TEXT_CONTRAST,
                "button edge at " + viewport.width + "px " + mode.label + " " + state);
            }
          }
        }
        for (const control of controls) {
          const outline = focusRead(control, ["outline"]);
          const color = focusRead(control, ["outline-color"]) ?? /(?:#|rgb).*$/.exec(outline ?? "")?.[0];
          assert(color, "no focus outline on: " + control.textContent.trim());
          const outlineColor = parseCssColor(color);
          assert.equal(outlineColor.a, 1, "expected opaque focus outline on: " + control.textContent.trim());
          if (control.classList.contains("skip")) {
            const surfaces = mode.lightsky ? skipLightSurfaces : skipDarkSurfaces;
            for (const [label, surface] of surfaces) {
              assertContrast(outlineColor, surface, MIN_NON_TEXT_CONTRAST,
                "focus outline on \"" + control.textContent.trim() + "\" over " + label + " at " + viewport.width + "px " + mode.label);
            }
            assertSurfaceContrast(
              outlineColor,
              surfaceColors(focusRead, header, { live: mode.live }),
              MIN_NON_TEXT_CONTRAST,
              "focus outline on \"" + control.textContent.trim() + "\" over header at " + viewport.width + "px " + mode.label
            );
            const offsetMatch = /^(\d+(?:\.\d+)?)px$/.exec(focusRead(control, ["outline-offset"]) ?? "");
            const offset = offsetMatch ? Number(offsetMatch[1]) : 0;
            assert(offset > 0, "expected positive outline-offset on: " + control.textContent.trim());
            const shadow = focusRead(control, ["box-shadow"]) ?? "";
            const haloMatch = /^0\s+0\s+0\s+(\d+(?:\.\d+)?)px\s+((?:#|rgb).+)$/.exec(shadow);
            assert(haloMatch, "expected solid outer two-color focus halo on: " + control.textContent.trim());
            const haloSpread = Number(haloMatch[1]);
            assert(haloSpread >= offset, "focus halo spread " + haloSpread + "px is smaller than outline-offset " + offset + "px");
            const haloColor = parseCssColor(haloMatch[2]);
            assert.equal(haloColor.a, 1, "expected opaque focus halo on: " + control.textContent.trim());
            assertContrast(outlineColor, haloColor, MIN_NON_TEXT_CONTRAST,
              "focus halo on \"" + control.textContent.trim() + "\" at " + viewport.width + "px " + mode.label);
            if (!mode.lightsky) {
              assertSurfaceContrast(haloColor, surfaceColors(focusRead, control, { live: mode.live }), MIN_NON_TEXT_CONTRAST,
                "static focus halo against skip link background at " + viewport.width + "px " + mode.label);
              for (const [label, surface] of skipStaticLightSurfaces) {
                assertContrast(haloColor, surface, MIN_NON_TEXT_CONTRAST,
                  "static focus halo on \"" + control.textContent.trim() + "\" over " + label + " at " + viewport.width + "px " + mode.label);
              }
            }
          } else {
            assertSurfaceContrast(
              outlineColor,
              surfaceColors(focusRead, control.parentElement, { live: mode.live }),
              MIN_NON_TEXT_CONTRAST,
              "focus outline on \"" + control.textContent.trim() + "\" at " + viewport.width + "px " + mode.label
            );
          }
        }
      }
    }
  } finally {
    root.classList.remove("live", "lightsky");
  }
}

function validateForcedColors(blocks, document) {
  const root = document.documentElement;
  const header = document.querySelector("header");
  assert(header, "missing header element for forced-colors check");
  const plates = SCRIM_SELECTORS.flatMap((selector) => {
    const matched = document.querySelectorAll(selector);
    assert(matched.length > 0, "missing scrim plate for forced-colors check: " + selector);
    return matched.map((element) => [selector, element]);
  });
  const buttons = document.querySelectorAll("button");
  assert(buttons.length > 0, "missing button elements for forced-colors check");
  const cropBars = document.querySelectorAll(".crop b");
  assert(cropBars.length > 0, "missing .crop b elements for forced-colors check");
  const modes = [
    { live: false, lightsky: false, label: "static" },
    { live: true, lightsky: false, label: "live night" },
    { live: true, lightsky: true, label: "live lightsky" }
  ];
  try {
    for (const viewport of ALL_VIEWPORTS) {
      const read = createCascade(blocks, viewport, "", { forcedColors: true });
      for (const mode of modes) {
        root.classList.toggle("live", mode.live);
        root.classList.toggle("lightsky", mode.lightsky);
        const where = viewport.width + "x" + viewport.height + " " + mode.label;
        assert.equal(read(header, ["background", "background-color"], "before"), "Canvas",
          "header::before must resolve to Canvas under forced-colors at " + where);
        assert.equal(read(header, ["border-bottom"], "before"), "1px solid CanvasText",
          "header::before must have a CanvasText bottom border under forced-colors at " + where);
        for (const [selector, element] of plates) {
          assert.equal(read(element, ["background", "background-color"]), "Canvas",
            selector + " must resolve to Canvas under forced-colors at " + where);
          assert.equal(read(element, ["border"]), "1px solid CanvasText",
            selector + " must have a CanvasText border under forced-colors at " + where);
        }
        for (const button of buttons) {
          assert.equal(read(button, ["border"]), "1px solid ButtonBorder",
            "button \"" + button.textContent.trim() + "\" must have a ButtonBorder border under forced-colors at " + where);
        }
        if (mode.live) {
          for (const bar of cropBars) {
            assert.equal(read(bar, ["forced-color-adjust"]), "none",
              ".crop b must keep its own colors over the screenshot under forced-colors at " + where);
            const shadow = read(bar, ["box-shadow"]) ?? "";
            const edge = /^inset ([1-9]\d*)px 0 ((?:#|rgb).+)$/.exec(shadow);
            assert(edge, ".crop b must have a solid inset left edge at " + where + ", got: " + shadow);
            const edgeColor = parseCssColor(edge[2]);
            assert.equal(edgeColor.a, 1, "expected an opaque .crop b left edge at " + where);
            assertSurfaceContrast(edgeColor, surfaceColors(read, bar, { live: mode.live }), MIN_NON_TEXT_CONTRAST,
              ".crop b left edge under forced-colors at " + where);
          }
        }
      }
    }
  } finally {
    root.classList.remove("live", "lightsky");
  }
}

function validateStaticVisibility(blocks, elements) {
  for (const viewport of ALL_VIEWPORTS) {
    const read = createCascade(blocks, viewport, "");
    for (const element of elements) {
      if (isHiddenFromReaders(element) || !(element.ownText.trim() || element.tagName === "IMG")) continue;
      for (let node = element; node; node = node.parentElement) {
        const where = element.tagName + " \"" + element.ownText.trim().slice(0, 40) + "\" at " + viewport.width + "px";
        assert(Number(read(node, ["opacity"]) ?? 1) === 1, "faded without JavaScript: " + where);
        assert(read(node, ["display"]) !== "none", "not shown without JavaScript: " + where);
        assert((read(node, ["visibility"]) ?? "visible") === "visible", "hidden without JavaScript: " + where);
        assert(node.getAttribute("hidden") === null, "hidden attribute without JavaScript: " + where);
      }
    }
  }
}

function horizontalGap(read, element) {
  const value = read(element, ["column-gap", "gap"]);
  if (value === null) return 0;
  const parts = value.trim().split(/\s+/);
  return Number.parseFloat(parts.length > 1 ? parts[1] : parts[0]);
}

function validateReflow(blocks, document) {
  const root = document.documentElement;
  const header = document.querySelector("header");
  const clock = document.querySelector("#clock");
  const copyButtons = document.querySelectorAll("[data-copy]");
  assert(header, "missing header element");
  assert(clock, "missing clock element");
  assert(copyButtons.length > 0, "expected copy buttons");
  const installCodes = copyButtons.map((button) => {
    const code = button.parentElement.querySelector("code");
    assert(code, "copy button missing sibling code element: " + button.getAttribute("data-copy"));
    return code;
  });
  const typedCommand = document.querySelector(".issue .typed");
  assert(typedCommand, "missing .issue .typed element");
  const wrappingText = [...installCodes, typedCommand];

  try {
    for (const viewport of ALL_VIEWPORTS) {
      const read = createCascade(blocks, viewport, "");
      for (const live of [false, true]) {
        root.classList.toggle("live", live);
        const mode = viewport.width + "x" + viewport.height + (live ? " live" : " static");
        const headerDisplay = read(header, ["display"]);
        const gap = horizontalGap(read, header);
        assert(Number.isFinite(gap) && gap > 0, "header missing horizontal column gap at " + mode);
        if (!live || viewport.width <= 640) {
          assert.equal(headerDisplay, "flex", "header must use flex layout at " + mode);
          assert.equal(read(header, ["flex-wrap"]), "wrap", "header must wrap at " + mode);
          assert.equal(read(clock, ["display"]), "none", "decorative #clock must be hidden at " + mode);
        } else {
          assert.equal(headerDisplay, "grid", "header must use grid layout at " + mode);
          assert.notEqual(read(clock, ["display"]), "none", "decorative #clock must show at " + mode);
        }
        for (const code of wrappingText) {
          const tabindex = code.getAttribute("tabindex");
          const focusable = tabindex !== null && /^\s*\+?\d+\s*$/.test(tabindex);
          const whiteSpace = (read(code, ["white-space"]) ?? "normal").trim().split(/\s+/);
          const overflowWrap = read(code, ["overflow-wrap", "word-wrap"]) ?? "normal";
          const overflowX = read(code, ["overflow-x", "overflow"]) ?? "visible";
          if (!focusable) {
            assert(!whiteSpace.includes("nowrap") && !whiteSpace.includes("pre"),
              "unfocusable command text must wrap at " + mode + ": " + code.textContent);
            assert(["anywhere", "break-word"].includes(overflowWrap),
              "unfocusable command text must allow word breaking at " + mode + ": " + code.textContent);
            assert(!["auto", "scroll"].includes(overflowX),
              "unfocusable command text must not horizontally scroll at " + mode + ": " + code.textContent);
          }
        }
      }
    }
  } finally {
    root.classList.remove("live");
  }
}

const SPACING_PROPERTIES = new Set([
  "line-height",
  "letter-spacing",
  "word-spacing",
  "margin",
  "margin-top",
  "margin-bottom",
  "margin-block",
  "margin-block-start",
  "margin-block-end",
  "font"
]);

function validateTextSpacing(blocks, document, elements) {
  for (const { prelude, declarations } of blocks) {
    for (const { property, value } of declarations) {
      if (SPACING_PROPERTIES.has(property)) {
        assert(!/!\s*important\b/i.test(value), "styles.css locks " + property + " with !important in " + prelude);
      }
    }
  }
  const headings = elements.filter((element) => /^H[1-6]$/.test(element.tagName) && !isHiddenFromReaders(element));
  assert(headings.length > 0, "expected headings for text spacing check");
  for (const heading of headings) {
    assert(!/(?:&nbsp;|&#0*160;|&#x0*a0;|\u00a0)/i.test(heading.textContent),
      "heading must not contain non-breaking spaces: " + heading.textContent.trim());
  }
  const root = document.documentElement;
  const header = document.querySelector("header");
  const stages = document.querySelectorAll(".stage");
  const steps = document.querySelector("#steps");
  const caps = document.querySelector("#caps");
  const crop = document.querySelector(".crop");
  const windowShot = document.querySelector(".window .shot");
  assert(header, "missing header element for text spacing check");
  assert(stages.length > 0, "missing .stage elements for text spacing check");
  assert(steps && caps && crop && windowShot, "missing #steps, #caps, .crop, or .window .shot element for text spacing check");

  try {
    for (const viewport of ALL_VIEWPORTS) {
      const read = createCascade(blocks, viewport, "");
      for (const live of [false, true]) {
        root.classList.toggle("live", live);
        const mode = viewport.width + "x" + viewport.height + (live ? " live" : " static");
        for (const heading of headings) {
          const whiteSpace = (read(heading, ["white-space"]) ?? "normal").trim().split(/\s+/);
          const textWrap = (read(heading, ["text-wrap", "text-wrap-mode"]) ?? "wrap").trim().split(/\s+/);
          const overflowWrap = read(heading, ["overflow-wrap", "word-wrap"]) ?? "normal";
          assert(!whiteSpace.includes("nowrap") && !whiteSpace.includes("pre") && !textWrap.includes("nowrap"),
            "heading must allow wrapping at " + mode + ": " + heading.textContent.trim());
          assert(["break-word", "anywhere"].includes(overflowWrap),
            "heading must allow word breaking at " + mode + ": " + heading.textContent.trim());
        }
        if (!live) {
          const headerPosition = read(header, ["position"]) ?? "static";
          assert(!["absolute", "fixed"].includes(headerPosition),
            "static header must stay in flow at " + mode + ": " + headerPosition);
        }
        if (live) {
          for (const stage of stages) {
            const height = read(stage, ["height"]);
            const maxHeight = read(stage, ["max-height"]);
            const rawOverflow = read(stage, ["overflow-y", "overflow-block", "overflow"]) ?? "visible";
            const overflowY = rawOverflow.trim().split(/\s+/).at(-1);
            assert(height === null || height === "auto",
              ".live .stage must not use a fixed height at " + mode + ": " + height);
            assert(maxHeight === null || maxHeight === "none",
              ".live .stage must not cap max-height at " + mode + ": " + maxHeight);
            assert(!["hidden", "clip"].includes(overflowY),
              ".live .stage must not clip vertical overflow at " + mode + ": " + overflowY);
          }
          for (const [label, list] of [["#steps", steps], ["#caps", caps]]) {
            const height = read(list, ["height"]);
            const maxHeight = read(list, ["max-height"]);
            assert(height === null || height === "auto",
              ".live " + label + " must not use a fixed height at " + mode + ": " + height);
            assert(maxHeight === null || maxHeight === "none",
              ".live " + label + " must not cap max-height at " + mode + ": " + maxHeight);
          }
          const cropPosition = read(crop, ["position"]) ?? "static";
          assert(!["absolute", "fixed"].includes(cropPosition),
            ".live .crop must not be positioned out of flow at " + mode + ": " + cropPosition);
          const shotTop = read(windowShot, ["top"]) ?? "auto";
          assert(!shotTop.endsWith("%"),
            ".live .window .shot top must not depend on fluid stage height at " + mode + ": " + shotTop);
        }
      }
    }
  } finally {
    root.classList.remove("live");
  }
}

const RESIZE_VIEWPORTS = [
  { width: 1440, height: 900 },
  { width: 1280, height: 720 }
];
const ROOT_FONT_SIZE_PX_DEFAULT = 16;
const TEXT_RESIZE_SCALE_MIN = 2;
const TEXT_RESIZE_RATIO_EPSILON = 1e-9;
const MIN_FOCUS_CLEARANCE_PX = 7;
const HEADER_CLEARANCE_HEIGHTS = [84, 112, 188];
const DOM_DEPTH_MAX = 64;
const CSS_VAR_EXPANSION_MAX = 16;
const FONT_SIZE_VALUE = /^(\d+\.?\d*|\.\d+)(rem|em|%)$/i;
const FONT_SHORTHAND_VALUE =
  /^(?:(?:normal|italic|oblique|small-caps|bold|bolder|lighter|\d{1,4})\s+)*(\d+\.?\d*|\.\d+)(rem|em|%)(?:\s*\/\s*(normal|(?:\d+\.?\d*|\.\d+)(?:rem|em|%)?))?\s+([a-zA-Z_-][\w\s,-]*)$/i;

function resolveRootTokens(blocks) {
  const tokens = new Map();
  for (const { prelude, declarations } of blocks) {
    for (const { property, value } of declarations) {
      if (!property.startsWith("--")) continue;
      assert.equal(prelude, ":root", property + " is set outside :root");
      tokens.set(property, value);
    }
  }
  return (value) => {
    let resolved = value;
    for (let step = 0; step < CSS_VAR_EXPANSION_MAX; step += 1) {
      let replaced = false;
      resolved = resolved.replace(/var\(\s*(--[\w-]+)\s*\)/g, (_, token) => {
        assert(tokens.has(token), "undefined CSS variable: " + token);
        replaced = true;
        return tokens.get(token);
      });
      if (!replaced) return resolved;
    }
    assert.fail("CSS variable expansion exceeded limit for: " + value);
  };
}

function parseFontSizeDeclaration(property, rawValue) {
  assert(property === "font" || property === "font-size",
    "unexpected font property in site validator: " + property);
  assert(typeof rawValue === "string", "expected string value for " + property);
  const trimmed = rawValue.trim();
  assert(!/!\s*important\b/i.test(trimmed),
    "styles.css must not lock " + property + " with !important: " + rawValue);
  if (trimmed.toLowerCase() === "inherit") return Object.freeze({ unit: "inherit" });
  if (property === "font-size") {
    const match = FONT_SIZE_VALUE.exec(trimmed);
    assert(match, "unsupported font-size declaration in site validator: " + rawValue);
    const amount = Number(match[1]);
    assert(Number.isFinite(amount), "non-finite font-size amount: " + rawValue);
    assert(amount > 0, "non-positive font-size amount: " + rawValue);
    return Object.freeze({ unit: match[2].toLowerCase(), amount });
  }
  const normalized = trimmed.replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, "Q");
  const match = FONT_SHORTHAND_VALUE.exec(normalized);
  assert(match, "unsupported font declaration in site validator: " + rawValue);
  const amount = Number(match[1]);
  assert(Number.isFinite(amount), "non-finite font shorthand size: " + rawValue);
  assert(amount > 0, "non-positive font shorthand size: " + rawValue);
  if (match[3] !== undefined && match[3].toLowerCase() !== "normal") {
    const lineHeight = Number.parseFloat(match[3]);
    assert(Number.isFinite(lineHeight), "non-finite font shorthand line-height: " + rawValue);
    assert(lineHeight > 0, "non-positive font shorthand line-height: " + rawValue);
  }
  return Object.freeze({ unit: match[2].toLowerCase(), amount });
}

function applyFontSizeToken(token, parentSizePx, rootComputedSizePx) {
  assert(Number.isFinite(parentSizePx), "non-finite parent font-size");
  assert(parentSizePx > 0, "non-positive parent font-size");
  assert(Number.isFinite(rootComputedSizePx), "non-finite root font-size");
  assert(rootComputedSizePx > 0, "non-positive root font-size");
  if (token.unit === "inherit") return parentSizePx;
  if (token.unit === "rem") return token.amount * rootComputedSizePx;
  if (token.unit === "em") return token.amount * parentSizePx;
  if (token.unit === "%") return (token.amount / 100) * parentSizePx;
  assert.fail("unexpected font-size unit: " + token.unit);
}

function computedFontSize(read, rootElement, element, browserRootSizePx, cache) {
  assert(rootElement && rootElement.tagName === "HTML", "expected HTML root element");
  assert(element, "expected target element for computed font-size");
  assert(Number.isFinite(browserRootSizePx), "non-finite browser root font-size");
  assert(browserRootSizePx > 0, "non-positive browser root font-size");
  if (!cache.has(rootElement)) {
    const rootDeclaration = read.declaration(rootElement, ["font", "font-size"]);
    const rootSizePx = rootDeclaration === null
      ? browserRootSizePx
      : applyFontSizeToken(
        parseFontSizeDeclaration(rootDeclaration.property, rootDeclaration.value),
        browserRootSizePx,
        browserRootSizePx
      );
    assert(Number.isFinite(rootSizePx), "non-finite root computed font-size");
    assert(rootSizePx > 0, "non-positive root computed font-size");
    cache.set(rootElement, rootSizePx);
  }
  if (cache.has(element)) return cache.get(element);
  const rootComputedSizePx = cache.get(rootElement);
  const chain = [];
  for (let node = element; node && !cache.has(node); node = node.parentElement) {
    assert(chain.length < DOM_DEPTH_MAX, "DOM depth exceeded limit for font-size calculation");
    chain.push(node);
  }
  for (let index = chain.length - 1; index >= 0; index -= 1) {
    const node = chain[index];
    assert(node.parentElement && cache.has(node.parentElement),
      "disconnected element in font-size calculation: " + node.tagName);
    const parentSizePx = cache.get(node.parentElement);
    const declaration = read.declaration(node, ["font", "font-size"]);
    const sizePx = declaration === null
      ? parentSizePx
      : applyFontSizeToken(
        parseFontSizeDeclaration(declaration.property, declaration.value),
        parentSizePx,
        rootComputedSizePx
      );
    assert(Number.isFinite(sizePx), "non-finite computed font-size on " + node.tagName);
    assert(sizePx > 0, "non-positive computed font-size on " + node.tagName);
    cache.set(node, sizePx);
  }
  return cache.get(element);
}

function validateTextResize(blocks, document, elements) {
  const resolveToken = resolveRootTokens(blocks);
  for (const { prelude, declarations } of blocks) {
    if (prelude === "@font-face") continue;
    for (const { property, value } of declarations) {
      if (property === "font" || property === "font-size") {
        parseFontSizeDeclaration(property, resolveToken(value));
      }
    }
  }
  const body = document.body;
  const root = document.documentElement;
  assert(body, "missing document body for text resize check");
  assert(root, "missing document root for text resize check");
  const readable = elements.filter((element) => element.ownText.trim() && !isHiddenFromReaders(element) &&
    hasAncestor(element, body) && element.tagName !== "SCRIPT");
  assert(readable.length > 0, "expected readable text elements for text resize check");
  const rootResizeViewports = [...ALL_VIEWPORTS, ...RESIZE_VIEWPORTS.filter((candidate) =>
    !ALL_VIEWPORTS.some((existing) => existing.width === candidate.width && existing.height === candidate.height))];
  const rootScaledPx = ROOT_FONT_SIZE_PX_DEFAULT * TEXT_RESIZE_SCALE_MIN;
  try {
    for (const viewport of rootResizeViewports) {
      const baseRead = createCascade(blocks, viewport, "");
      for (const live of [false, true]) {
        root.classList.toggle("live", live);
        const mode = viewport.width + "x" + viewport.height + (live ? " live" : " static");
        const baseCache = new Map();
        const root200Cache = new Map();
        for (const element of readable) {
          const baseSizePx = computedFontSize(baseRead, root, element, ROOT_FONT_SIZE_PX_DEFAULT, baseCache);
          const root200SizePx = computedFontSize(baseRead, root, element, rootScaledPx, root200Cache);
          const rootRatio = root200SizePx / baseSizePx;
          const label = element.tagName + " \"" + element.ownText.trim().slice(0, 40) + "\" at " + mode;
          assert(rootRatio >= TEXT_RESIZE_SCALE_MIN - TEXT_RESIZE_RATIO_EPSILON,
            "200% root font-size scaling " + rootRatio.toFixed(2) + "x is below 2.00x for " + label);
        }
      }
    }
    for (const viewport of RESIZE_VIEWPORTS) {
      assert.equal(viewport.width % TEXT_RESIZE_SCALE_MIN, 0,
        "resize viewport width must divide evenly by scale: " + viewport.width);
      assert.equal(viewport.height % TEXT_RESIZE_SCALE_MIN, 0,
        "resize viewport height must divide evenly by scale: " + viewport.height);
      const zoomedViewport = {
        width: viewport.width / TEXT_RESIZE_SCALE_MIN,
        height: viewport.height / TEXT_RESIZE_SCALE_MIN
      };
      const baseRead = createCascade(blocks, viewport, "");
      const zoomedRead = createCascade(blocks, zoomedViewport, "");
      for (const live of [false, true]) {
        root.classList.toggle("live", live);
        const mode = viewport.width + "x" + viewport.height + (live ? " live" : " static");
        const baseCache = new Map();
        const zoomedCache = new Map();
        for (const element of readable) {
          const baseSizePx = computedFontSize(baseRead, root, element, ROOT_FONT_SIZE_PX_DEFAULT, baseCache);
          const zoomedSizePx = computedFontSize(zoomedRead, root, element, ROOT_FONT_SIZE_PX_DEFAULT, zoomedCache);
          const zoomRatio = (zoomedSizePx * TEXT_RESIZE_SCALE_MIN) / baseSizePx;
          const label = element.tagName + " \"" + element.ownText.trim().slice(0, 40) + "\" at " + mode;
          assert(zoomRatio >= TEXT_RESIZE_SCALE_MIN - TEXT_RESIZE_RATIO_EPSILON,
            "200% zoom scaling " + zoomRatio.toFixed(2) + "x is below 2.00x for " + label);
        }
      }
    }
  } finally {
    root.classList.remove("live");
  }
}

function validateFonts(root, blocks, preloads) {
  const faces = blocks.filter(({ prelude }) => prelude === "@font-face");
  const styles = blocks.filter(({ prelude }) => prelude !== "@font-face");
  assert(faces.length > 0, "expected self-hosted fonts");
  const references = new Set();
  for (const { declarations } of faces) {
    const values = Object.fromEntries(declarations.map(({ property, value }) => [property, value]));
    const family = values["font-family"];
    assert.equal(values["font-display"], "swap", family + " must show text while it loads");
    assert(styles.some((block) => block.declarations.some(({ value }) => value.includes(family))),
      "unused font: " + family);
    const reference = /^url\("([^"]+)"\) format\("woff2"\)$/.exec(values.src)?.[1];
    assert(reference, "expected one woff2 source for " + family);
    references.add(reference);
    const file = siteFile(root, new URL(reference, PAGE_URL).pathname);
    assert.equal(fs.readFileSync(file).toString("latin1", 0, 4), "wOF2", "not a woff2 font: " + reference);
    const license = fs.readFileSync(path.join(path.dirname(file), "LICENSE"), "utf8");
    assert(/SIL OPEN FONT LICENSE Version 1\.1/i.test(license), "missing font license for " + family);
  }
  for (const reference of preloads) {
    assert(references.has(reference), "preloaded font is not the one styles.css loads: " + reference);
  }
}

function validateAssets(root, references) {
  const used = new Set();
  for (const reference of references) {
    const url = new URL(reference, PAGE_URL);
    if (url.origin !== PAGE_URL.origin || !url.pathname.startsWith("/assets/")) continue;
    const file = siteFile(root, url.pathname);
    used.add(file);
    const version = url.searchParams.get("v");
    if (version !== null) {
      assert.equal(version, createHash("sha256").update(fs.readFileSync(file)).digest("hex"),
        "stale version in " + reference);
    }
  }
  for (const entry of fs.readdirSync(path.join(root, "assets"), { recursive: true, withFileTypes: true })) {
    const file = path.join(entry.parentPath, entry.name);
    if (entry.isFile() && entry.name !== "LICENSE") assert(used.has(file), "unused asset: " + path.relative(root, file));
  }
}

function resourceReferences(elements) {
  const references = [];
  for (const element of elements) {
    const srcset = element.getAttribute("srcset");
    if (srcset !== null) references.push(...srcset.split(",").map((candidate) => candidate.trim().split(/\s+/)[0]));
    if (element.getAttribute("src") !== null) references.push(element.getAttribute("src"));
    if (element.tagName === "LINK" && element.getAttribute("rel") !== "canonical") {
      references.push(element.getAttribute("href"));
    }
    if (element.getAttribute("property") === "og:image") references.push(element.getAttribute("content"));
  }
  return references;
}

function validateShareCard(root, document, elements) {
  const read = (attribute, name) => {
    const tags = elements.filter((element) => element.tagName === "META" && element.getAttribute(attribute) === name);
    assert.equal(tags.length, 1, "expected one " + name + " tag");
    const content = tags[0].getAttribute("content");
    assert(content?.trim(), "empty " + name + " tag");
    return content;
  };
  const canonical = elements.find((element) => element.getAttribute("rel") === "canonical")?.getAttribute("href");
  assert(canonical, "missing canonical link");
  assert.equal(new URL(read("property", "og:url")).href, new URL(canonical).href, "og:url is not the canonical link");
  assert.equal(read("property", "og:title"), document.querySelector("title").textContent, "og:title is not the page title");
  assert.equal(read("property", "og:description"), read("name", "description"), "og:description is not the page description");

  const reference = read("property", "og:image");
  assert(URL.canParse(reference), "og:image must be an absolute URL: " + reference);
  const image = fs.readFileSync(siteFile(root, new URL(reference).pathname));
  assert.equal(image.toString("latin1", 0, 8), "\x89PNG\r\n\x1a\n", "not a PNG image: " + reference);
  assert.equal(read("property", "og:image:width"), String(image.readUInt32BE(16)), "og:image:width is not the width of the image");
  assert.equal(read("property", "og:image:height"), String(image.readUInt32BE(20)), "og:image:height is not the height of the image");

  assert.equal(read("name", "twitter:card"), "summary_large_image");
  for (const name of ["image", "image:alt"]) {
    assert.equal(read("name", "twitter:" + name), read("property", "og:" + name), "twitter:" + name + " is not og:" + name);
  }
}

function validateCss(root, document, elements) {
  const css = fs.readFileSync(siteFile(root, "/styles.css"), "utf8");
  assert(css.trim(), "empty styles.css");
  const { blocks, urls } = parseCss(css);
  const files = urls.filter((target) => !target.startsWith("#"));
  const references = [...files, ...resourceReferences(elements)];
  for (const target of references) {
    const url = new URL(target, PAGE_URL);
    assert.equal(url.origin, PAGE_URL.origin, "the page must not load from another site: " + target);
    siteFile(root, url.pathname);
  }
  validateAssets(root, references);
  validateFonts(root, blocks, elements
    .filter((element) => element.getAttribute("rel") === "preload" && element.getAttribute("as") === "font")
    .map((element) => element.getAttribute("href")));
  validateContrast(blocks, elements);
  validateForcedColors(blocks, document);
  validateStaticVisibility(blocks, elements);
  validateReflow(blocks, document);
  validateTextSpacing(blocks, document, elements);
  validateTextResize(blocks, document, elements);
  validateFocusClearance(blocks, document, elements);
  return blocks;
}

function parseScrollPaddingTop(rawValue) {
  assert(typeof rawValue === "string" && rawValue.trim().length > 0, "missing scroll-padding-top on html");
  const match = /^\s*calc\(\s*var\(\s*--header-h\s*,\s*(\d+(?:\.\d+)?)px\s*\)\s*\+\s*(\d+(?:\.\d+)?)px\s*\)\s*$/i.exec(rawValue);
  assert(match, "html scroll-padding-top must bind to --header-h with a numeric fallback and px offset: " + rawValue);
  const fallbackPx = Number(match[1]);
  const extraPx = Number(match[2]);
  assert(Number.isFinite(fallbackPx) && fallbackPx > 0, "invalid scroll-padding-top --header-h fallback: " + rawValue);
  assert(Number.isFinite(extraPx) && extraPx > 0, "invalid scroll-padding-top extra clearance: " + rawValue);
  return {
    fallbackPx,
    extraPx,
    resolve: (headerHeightPx) => (headerHeightPx ?? fallbackPx) + extraPx
  };
}

function focusRingExtent(focusRead, control) {
  const outline = focusRead(control, ["outline"]) ?? "";
  const widthMatch = /^(\d+(?:\.\d+)?)px\b/.exec(outline.trim());
  const outlineWidth = widthMatch ? Number(widthMatch[1]) : 0;
  const offsetMatch = /^(\d+(?:\.\d+)?)px$/.exec((focusRead(control, ["outline-offset"]) ?? "").trim());
  const outlineOffset = offsetMatch ? Number(offsetMatch[1]) : 0;
  return outlineWidth + outlineOffset;
}

function validateFocusClearance(blocks, document, elements) {
  const root = document.documentElement;
  const header = document.querySelector("header");
  const controls = elements.filter((element) => ["A", "BUTTON"].includes(element.tagName));
  assert(root, "missing html element for focus clearance check");
  assert(header, "missing header element for focus clearance check");
  assert(controls.length > 0, "expected focusable controls for focus clearance check");
  const viewports = [...VIEWPORTS, ...RESIZE_VIEWPORTS.filter((candidate) =>
    !VIEWPORTS.some((existing) => existing.width === candidate.width && existing.height === candidate.height))];
  try {
    for (const viewport of viewports) {
      const read = createCascade(blocks, viewport, "");
      const focusRead = createCascade(blocks, viewport, "focus");
      for (const live of [false, true]) {
        root.classList.toggle("live", live);
        const mode = viewport.width + "x" + viewport.height + (live ? " live" : " static");
        const scrollPadding = parseScrollPaddingTop(read(root, ["scroll-padding-top"]));
        const ringExtent = Math.max(
          MIN_FOCUS_CLEARANCE_PX,
          ...controls.map((control) => focusRingExtent(focusRead, control))
        );
        assert(scrollPadding.extraPx >= ringExtent,
          "scroll-padding-top extra clearance " + scrollPadding.extraPx + "px is below " + ringExtent + "px at " + mode);
        assert(scrollPadding.resolve(null) >= scrollPadding.fallbackPx + ringExtent,
          "fallback scroll-padding-top does not clear focus ring at " + mode);
        for (const headerHeight of HEADER_CLEARANCE_HEIGHTS) {
          const resolved = scrollPadding.resolve(headerHeight);
          assert(resolved >= headerHeight + ringExtent,
            "scroll-padding-top " + resolved + "px does not clear " + headerHeight + "px header + " + ringExtent + "px focus ring at " + mode);
        }
        if (live) {
          assert.equal(read(header, ["position"]), "fixed", "live header must be fixed at " + mode);
        }
      }
    }
  } finally {
    root.classList.remove("live");
  }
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
  assert(appScript.getAttribute("defer") !== null, "app.js must be loaded with defer");
  assert(appScript.getAttribute("async") === null, "app.js must not be loaded with async");
}

function snapshot(elements) {
  return elements.map((element) => [
    element.textContent,
    element.getAttribute("style"),
    [...element.style.written],
    ["on", "dark", "lightsky"].map((name) => element.classList.contains(name))
  ]);
}

function startApp({ html, appSource }, { viewport = VIEWPORTS[0], reducedMotion = false } = {}) {
  const { document, elements, page } = parseHtmlDocument(html);
  const listeners = createListeners();
  const mediaQueries = [];
  const resizeObservers = new Set();
  const frames = new Map();
  let nextFrameId = 1;
  const timers = new Map();
  let currentViewport = { ...viewport };
  let currentReducedMotion = reducedMotion;
  let headerHeightOverride = null;
  let reloads = 0;
  let layoutReads = 0;
  const sections = elements.filter((element) => element.getAttribute("data-from") !== null);
  class MockResizeObserver {
    constructor(callback) {
      this.callback = callback;
      this.targets = new Set();
      resizeObservers.add(this);
    }
    observe(target) {
      this.targets.add(target);
    }
    unobserve(target) {
      this.targets.delete(target);
    }
    disconnect() {
      this.targets.clear();
      resizeObservers.delete(this);
    }
  }
  const window = {
    document,
    navigator: {},
    ResizeObserver: MockResizeObserver,
    get innerWidth() {
      return page.readLayout(currentViewport.width);
    },
    get innerHeight() {
      return page.readLayout(currentViewport.height);
    },
    scrollY: 0,
    matchMedia(query) {
      const queryListeners = createListeners();
      const list = {
        media: query,
        get matches() {
          return screenMatches(query, currentViewport, currentReducedMotion);
        },
        addEventListener: queryListeners.add
      };
      mediaQueries.push({ list, listeners: queryListeners });
      return list;
    },
    getComputedStyle: () => page.readLayout({ paddingTop: "90px" }),
    AbortController,
    location: { reload: () => { reloads += 1; } },
    addEventListener: listeners.add,
    requestAnimationFrame(callback) {
      const id = nextFrameId++;
      frames.set(id, callback);
      return id;
    },
    cancelAnimationFrame(id) {
      frames.delete(id);
    },
    setTimeout(callback, delay) {
      assert(delay > 0, "expected a positive delay");
      timers.set(callback, callback);
      return callback;
    },
    clearTimeout: (timer) => timers.delete(timer)
  };
  page.readLayout = (value) => {
    layoutReads += 1;
    return value;
  };
  page.rect = (element) => {
    const index = sections.findIndex((section) => section === element || hasAncestor(element, section));
    const isSection = sections.includes(element);
    const top = Math.max(0, index) * SECTION_HEIGHT - window.scrollY;
    const width = currentViewport.width;
    const height = element.tagName === "HEADER" && headerHeightOverride !== null
      ? headerHeightOverride
      : isSection ? SECTION_HEIGHT : 200;
    return page.readLayout({
      left: 0, top, width: isSection ? width : index < 0 ? width / 10 : width / 2, height
    });
  };
  const context = vm.createContext(window);
  vm.runInContext(appSource, context, { filename: "site/app.js", timeout: SCRIPT_TIMEOUT_MS });
  const flushFrames = () => {
    const pending = [...frames.entries()];
    frames.clear();
    for (const [, frame] of pending) frame(0);
  };
  const dispatch = (eventType) => {
    listeners.dispatch(eventType);
    flushFrames();
  };
  const updateMedia = ({ viewport: nextViewport = currentViewport, reducedMotion: nextReducedMotion = currentReducedMotion }) => {
    const previous = mediaQueries.map(({ list }) => list.matches);
    const resized = nextViewport.width !== currentViewport.width || nextViewport.height !== currentViewport.height;
    currentViewport = { ...nextViewport };
    currentReducedMotion = nextReducedMotion;
    if (resized) listeners.dispatch("resize");
    mediaQueries.forEach(({ list, listeners: queryListeners }, index) => {
      if (list.matches !== previous[index]) queryListeners.dispatch("change", { matches: list.matches, media: list.media });
    });
  };
  return {
    context,
    document,
    elements,
    timers,
    dispatch,
    updateMedia,
    resizeHeader(nextHeight) {
      const header = document.querySelector("header");
      headerHeightOverride = nextHeight;
      for (const observer of [...resizeObservers]) {
        if (observer.targets.has(header)) observer.callback([{ target: header }]);
      }
      flushFrames();
    },
    resizeObserverCount: () => resizeObservers.size,
    pageHeight: sections.length * SECTION_HEIGHT,
    reloads: () => reloads,
    layoutReads: () => layoutReads,
    pendingFrames: () => frames.size,
    listenerCount: listeners.count,
    queueScroll(position) {
      window.scrollY = position;
      listeners.dispatch("scroll");
    },
    scrollTo(position) {
      window.scrollY = position;
      dispatch("scroll");
    }
  };
}

async function validateModeSwitch(source, cssBlocks) {
  const portrait = { width: 768, height: 1024 };
  const landscape = { width: 844, height: 390 };
  const narrow = { width: 320, height: 568 };
  const portraitRead = createCascade(cssBlocks, portrait, "");
  const staticApp = startApp(source, { viewport: landscape });
  const staticSnapshot = snapshot(staticApp.elements);
  const staticPhase = staticApp.document.querySelector("#phase").getAttribute("d");

  const app = startApp(source, { viewport: portrait });
  const root = app.document.documentElement;
  const image = app.document.querySelector("#pan img");
  const readsDuring = (action) => {
    const before = app.layoutReads();
    action();
    return app.layoutReads() - before;
  };
  const queueFrameInFullLiveState = () => {
    const showsEveryClass = () => ["lightsky", "dark"].every((name) => root.classList.contains(name));
    let position = 0;
    for (app.scrollTo(position); !showsEveryClass(); app.scrollTo(position)) {
      position += SCROLL_STEP;
      assert(position < app.pageHeight, "no scroll position shows every live class");
    }
    app.queueScroll(position);
    assert.equal(app.pendingFrames(), 1, "a scroll must queue one frame");
  };
  const assertStill = (change) => {
    assert.equal(app.reloads(), 0, change + " must not reload the page");
    assert.equal(app.pendingFrames(), 0, change + " must cancel the pending frame");
    assert.equal(app.resizeObserverCount(), 0, change + " must disconnect ResizeObserver");
    assert(!root.classList.contains("live"), change + " must leave live mode");
    for (const eventType of ["scroll", "resize", "load"]) {
      assert.equal(app.listenerCount(eventType), 0, change + " must unbind the " + eventType + " listener");
    }
    const reads = readsDuring(() => {
      image.dispatchEvent("load");
      app.resizeHeader(140);
      app.scrollTo(4000);
    });
    assert.equal(reads, 0, change + " must stop layout reads");
    assert.deepEqual(snapshot(app.elements), staticSnapshot, change + " must restore the static page");
    assert.equal(app.document.querySelector("#phase").getAttribute("d"), staticPhase, change + " must restore the moon phase");
  };
  const assertLive = (change) => {
    assert.equal(app.reloads(), 0, change + " must not reload the page");
    assert(root.classList.contains("live"), change + " must enter live mode");
    assert.equal(app.resizeObserverCount(), 1, change + " must attach ResizeObserver");
    for (const eventType of ["scroll", "resize", "load"]) {
      assert.equal(app.listenerCount(eventType), 1, change + " must bind one " + eventType + " listener");
    }
    assert.equal(readsDuring(() => app.scrollTo(2500)), 0, change + " must not read layout while scrolling");
    assert.notDeepEqual(snapshot(app.elements), staticSnapshot, change + " must animate on scroll");
    for (const [what, action] of [
      ["resize", () => app.dispatch("resize")],
      ["page load", () => app.dispatch("load")],
      ["image load", () => image.dispatchEvent("load")]
    ]) {
      assert(readsDuring(action) > 0, "after " + change + ", " + what + " must measure the layout again");
    }
    const scrollPadding = parseScrollPaddingTop(portraitRead(root, ["scroll-padding-top"]));
    for (const headerHeight of [...HEADER_CLEARANCE_HEIGHTS, 132, 200]) {
      app.resizeHeader(headerHeight);
      const written = root.style.written.get("--header-h");
      assert.equal(written, headerHeight + "px",
        "after " + change + ", header resize must update --header-h to " + headerHeight + "px");
      const resolved = scrollPadding.resolve(Number.parseFloat(written));
      assert(resolved >= headerHeight + MIN_FOCUS_CLEARANCE_PX,
        "after " + change + ", scroll-padding-top " + resolved + "px must clear " + headerHeight + "px header");
    }
  };

  const readsBeforeFonts = app.layoutReads();
  await settle();
  assert(app.layoutReads() > readsBeforeFonts, "loaded fonts must measure the layout again");
  assertLive("starting in portrait");

  queueFrameInFullLiveState();
  app.updateMedia({ viewport: landscape });
  assertStill("rotating to short landscape");
  app.updateMedia({ viewport: portrait });
  assertLive("rotating back to portrait");
  queueFrameInFullLiveState();
  app.updateMedia({ viewport: narrow });
  assertStill("resizing to narrow width");
  app.updateMedia({ viewport: portrait });
  assertLive("resizing back to wide portrait");
  queueFrameInFullLiveState();
  app.updateMedia({ reducedMotion: true });
  assertStill("enabling reduced motion");
  app.updateMedia({ reducedMotion: false });
  assertLive("disabling reduced motion");

  const interrupted = startApp(source, { viewport: portrait });
  interrupted.document.documentElement.style.setProperty("font-size", "125%");
  interrupted.updateMedia({ viewport: landscape });
  assert.equal(interrupted.document.documentElement.style.written.get("font-size"), "125%",
    "leaving live mode must preserve unrelated inline styles on html");
  assert(!interrupted.document.documentElement.style.written.has("--header-h"),
    "leaving live mode must remove --header-h from html");
  interrupted.document.documentElement.style.removeProperty("font-size");
  const readsBeforeLateFonts = interrupted.layoutReads();
  await settle();
  assert.equal(interrupted.layoutReads(), readsBeforeLateFonts, "fonts that load after live mode ends must not read layout");
  assert.deepEqual(snapshot(interrupted.elements), staticSnapshot, "fonts that load after live mode ends must keep the static page");
}

function validateStillPage(source, options) {
  const app = startApp(source, options);
  const before = snapshot(app.elements.filter((element) => !isHiddenFromReaders(element)));
  assert(!app.document.documentElement.classList.contains("live"), "reduced motion, a narrow window, or a short landscape window must keep the static page");
  for (const eventType of ["load", "resize"]) app.dispatch(eventType);
  app.scrollTo(app.pageHeight / 2);
  assert.deepEqual(snapshot(app.elements.filter((element) => !isHiddenFromReaders(element))), before,
    "the static page must not move on scroll");
  assert.equal(app.reloads(), 0, "static mode must not reload the page");
}

function validateScroll(source, viewport, cssBlocks) {
  const app = startApp(source, { viewport });
  const { document } = app;
  assert(document.documentElement.classList.contains("live"), "expected the scroll story when motion is allowed");
  for (const eventType of ["load", "resize"]) app.dispatch(eventType);

  const root = document.documentElement;
  const header = document.querySelector("header");
  const headerLinks = header.querySelectorAll("a");
  const read = createCascade(cssBlocks, viewport, "");
  const sceneBases = SCENE_FILLS.map(parseCssColor);
  const skies = document.querySelectorAll(".sky");
  assert(skies.length > 0, "expected .sky layers");
  const skyStops = skies.map((el) => topSurfaceColor(read, el));
  const daySection = document.querySelector(".day");
  const installSection = document.querySelector("#install");
  assert(daySection && installSection, "expected .day and #install sections");
  const dayTop = daySection.getBoundingClientRect().top;
  const installTop = installSection.getBoundingClientRect().top;
  const barHeight = header.offsetHeight;
  const dayColor = topSurfaceColor(read, daySection);
  const installColor = topSurfaceColor(read, installSection);
  const clock = document.querySelector("#clock");
  const typed = document.querySelector("#typed");
  const command = parseHtmlDocument(source.html).document.querySelector("#typed").textContent;
  const lists = ["#steps li", "#caps li"].map((selector) => document.querySelectorAll(selector));
  const seen = new Set();
  const positions = [];
  for (let position = 0; position <= app.pageHeight - viewport.height; position += SCROLL_STEP) positions.push(position);

  const down = [];
  const times = [];
  let isTyped = false;
  for (const position of positions) {
    const readsBefore = app.layoutReads();
    app.scrollTo(position);
    assert.equal(app.layoutReads(), readsBefore, "scroll frame at " + position + "px read DOM layout");
    down.push(JSON.stringify(snapshot(app.elements)));
    assert.match(clock.textContent, /^([01]\d|2[0-3]):[0-5]\d$/, "invalid clock");
    const [hours, minutes] = clock.textContent.split(":").map(Number);
    times.push((hours < 12 ? hours + 24 : hours) * 60 + minutes);
    assert(times.length < 2 || times.at(-1) >= times.at(-2), "the clock ran backwards while scrolling down");
    let skyColor = skyStops[0];
    for (let index = 1; index < skies.length; index += 1) {
      const rawOpacity = skies[index].style.opacity;
      const opacity = rawOpacity === "" ? Number(read(skies[index], ["opacity"]) ?? 1) : Number(rawOpacity);
      if (opacity > 0) skyColor = compositeOver({ ...skyStops[index], a: opacity }, skyColor);
    }
    const landed = position >= installTop - 60;
    const overDay = !landed && position > dayTop - barHeight;
    const overScene = !landed && !overDay;
    const baseColors = landed ? [installColor] : overDay ? [dayColor] : [skyColor, ...sceneBases];
    for (const link of headerLinks) {
      const fg = textColor(read, link);
      assertSurfaceContrast(
        fg,
        surfaceColors(read, link, { live: true, baseColors }),
        MIN_TEXT_CONTRAST,
        "header \"" + link.textContent.trim() + "\" at " + viewport.width + "px y=" + position + " (" + clock.textContent + ")"
      );
      if (root.classList.contains("lightsky") && overScene) {
        assertContrast(
          fg,
          skyColor,
          MIN_TEXT_CONTRAST,
          "lightsky header \"" + link.textContent.trim() + "\" over sky at " + viewport.width + "px y=" + position + " (" + clock.textContent + ")"
        );
      }
    }
    isTyped ||= typed.textContent === command;
    for (const list of lists) {
      assert(list.length > 1, "expected steps to scroll through");
      const shown = list.filter((element) => element.classList.contains("on"));
      assert.equal(shown.length, 1, "exactly one step must show at a time");
      seen.add(shown[0]);
    }
  }
  assert(times.at(-1) > times[0], "the clock must move with the scroll");
  assert(isTyped, "the command must be typed out in full");
  assert(lists.flat().every((element) => seen.has(element)), "a step never shows while scrolling");

  for (let index = positions.length - 1; index >= 0; index -= 1) {
    const readsBefore = app.layoutReads();
    app.scrollTo(positions[index]);
    assert.equal(app.layoutReads(), readsBefore, "scroll-up frame at " + positions[index] + "px read DOM layout");
    assert(JSON.stringify(snapshot(app.elements)) === down[index],
      "scrolling up shows another page than scrolling down at " + positions[index] + "px");
  }
}

const settle = () => new Promise((resolve) => setImmediate(resolve));

async function validateCopy(source) {
  const { context, document, timers } = startApp(source, { reducedMotion: true });
  const status = document.querySelector("[role]");
  assert.equal(status.getAttribute("role"), "status", "expected a status region for copy feedback");
  const buttons = document.querySelectorAll("[data-copy]");
  assert(buttons.length > 0, "expected copy buttons");

  let selected = null;
  let canCopySelection = true;
  let fallbackCalls = 0;
  context.getSelection = () => ({
    selectAllChildren: (element) => { selected = element; },
    removeAllRanges: () => { selected = null; }
  });
  document.execCommand = (action) => {
    assert.equal(action, "copy");
    assert(selected, "nothing selected to copy");
    fallbackCalls += 1;
    return canCopySelection;
  };
  const written = [];
  const working = { writeText: async (text) => { written.push(text); } };
  const denied = { writeText: async () => { throw new Error("clipboard denied"); } };

  const labelsByCommand = new Map();
  const commandsByLabel = new Map();
  for (const button of buttons) {
    const code = button.parentElement.querySelector("code");
    const command = button.getAttribute("data-copy");
    assert.equal(button.getAttribute("type"), "button");
    assert.equal(code.textContent, command, "the button copies another command than the one shown");
    const label = button.textContent;
    const visibleLabel = label.trim();
    const rawAccessibleLabel = button.getAttribute("aria-label") ?? "";
    const accessibleLabel = rawAccessibleLabel.trim();
    assert.equal(rawAccessibleLabel, accessibleLabel,
      "copy button aria-label must not have leading or trailing whitespace: " + command);
    assert(accessibleLabel.startsWith(visibleLabel + " ") && accessibleLabel.length > visibleLabel.length + 1,
      "copy button must have a descriptive aria-label starting with \"" + visibleLabel + " \": " + command);
    const normalizedLabel = accessibleLabel.toLowerCase().replace(/\s+/g, " ");
    if (labelsByCommand.has(command)) {
      assert.equal(labelsByCommand.get(command), accessibleLabel,
        "identical copy commands must share one aria-label: " + command);
    } else {
      labelsByCommand.set(command, accessibleLabel);
    }
    if (commandsByLabel.has(normalizedLabel)) {
      assert.equal(commandsByLabel.get(normalizedLabel), command,
        "distinct copy commands must have unique aria-label values: " + accessibleLabel);
    } else {
      commandsByLabel.set(normalizedLabel, command);
    }

    const click = async (clipboard, expectedLabel, expectedFallbackCalls) => {
      if (clipboard) context.navigator.clipboard = clipboard; else delete context.navigator.clipboard;
      fallbackCalls = 0;
      button.dispatchEvent("click");
      await settle();
      assert.equal(button.textContent, expectedLabel);
      assert.equal(button.getAttribute("aria-label"), accessibleLabel);
      assert.equal(fallbackCalls, expectedFallbackCalls);
      assert(status.textContent.trim(), "copy result must be announced");
      assert.equal(timers.size, 1, "copy feedback must have one reset timer");
    };
    canCopySelection = true;
    await click(working, "Copied", 0);
    assert.equal(written.at(-1), command);
    await click(denied, "Copied", 1);
    await click(null, "Copied", 1);
    assert.equal(selected, null, "a finished copy must clear the selection");
    canCopySelection = false;
    await click(denied, "Selected", 1);
    assert.equal(selected, code, "the command must stay selected when it cannot be copied");
    selected = null;

    const [reset] = timers.values();
    timers.clear();
    reset();
    assert.equal(button.textContent, label);
    assert.equal(button.getAttribute("aria-label"), accessibleLabel);
    assert.equal(status.textContent, "");
  }
}

async function validateSite(directory) {
  const root = fs.realpathSync(directory);
  const html = fs.readFileSync(siteFile(root, PAGE_URL.pathname), "utf8");
  const { document, elements } = parseHtmlDocument(html);
  assert(document.body, "missing document body");
  assert(!document.documentElement.classList.contains("live"), "the page must start static, without JavaScript");
  validateLandmarks(document, elements);
  const cssBlocks = validateCss(root, document, elements);
  validateShareCard(root, document, elements);
  const appFile = siteFile(root, "/app.js");
  validateReferences(root, document, elements, appFile);
  const source = { html, appSource: fs.readFileSync(appFile, "utf8") };
  validateStillPage(source, { reducedMotion: true });
  for (const viewport of STILL_VIEWPORTS) validateStillPage(source, { viewport });
  for (const viewport of VIEWPORTS) validateScroll(source, viewport, cssBlocks);
  await validateModeSwitch(source, cssBlocks);
  await validateCopy(source);
}

async function main() {
  if (process.argv.length === 3) {
    await validateSite(process.argv[2]);
    return;
  }
  assert.equal(process.argv.length, 2, "usage: node site/validate.js [document-root]");
  const imageRoot = fs.mkdtempSync(path.join(os.tmpdir(), "lune-site-"));
  try {
    execFileSync("docker", [
      "buildx", "build", "--platform", "linux/arm64", "--output", "type=local,dest=" + imageRoot, __dirname
    ], { stdio: "inherit" });
    await validateSite(path.join(imageRoot, "usr/share/nginx/html"));
  } finally {
    fs.rmSync(imageRoot, { recursive: true, force: true });
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
