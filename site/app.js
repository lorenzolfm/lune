"use strict";
{
  const $ = (q) => document.querySelector(q), $$ = (q) => [...document.querySelectorAll(q)];
  const root = document.documentElement;
  const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x));
  const mix = (a, b, k) => a + (b - a) * k;
  const span = (x, a, b) => clamp((x - a) / (b - a));
  const ease = (k) => k * k * (3 - 2 * k);

  const status = $("#status");
  let restore = null, timer = 0;
  const copySelected = (code) => {
    const selection = getSelection();
    selection.selectAllChildren(code);
    let copied = false;
    try { copied = document.execCommand("copy"); } catch { copied = false; }
    if (copied) selection.removeAllRanges();
    return copied;
  };
  const copy = async (button) => {
    let copied = true;
    try { await navigator.clipboard.writeText(button.dataset.copy); }
    catch { copied = copySelected(button.parentElement.querySelector("code")); }
    if (restore) { clearTimeout(timer); restore(); }
    button.textContent = copied ? "Copied" : "Selected";
    status.textContent = copied ? "Command copied." : "Command selected. Copy it with your keyboard.";
    restore = () => { button.textContent = "Copy"; status.textContent = ""; restore = null; };
    timer = setTimeout(() => restore?.(), 2000);
  };
  for (const button of $$("[data-copy]")) button.addEventListener("click", () => { copy(button); });

  const LAND = {
    "--sky":   ["#0c2c49", "#04101e", "#0b2944", "#7fb0bb", "#5fa3b3"],
    "--far":   ["#2f6780", "#143c56", "#2c5a72", "#88a3a8", "#d98f79"],
    "--snow":  ["#8fb9bf", "#3d6c84", "#7f9fae", "#f6d8c0", "#ffe3bd"],
    "--mid":   ["#1d4d68", "#0d2f48", "#1b4560", "#567f8d", "#a86a68"],
    "--shore": ["#123a53", "#08233a", "#123750", "#3a6373", "#6b4a58"],
    "--house": ["#0f3249", "#071d31", "#0e2e47", "#335667", "#583f50"],
    "--roof":  ["#0a2438", "#04131f", "#081f33", "#22435a", "#3f3044"],
    "--water": ["#2a6880", "#0d3049", "#2b5870", "#dcae98", "#ffa97a"],
    "--water2":["#1b4f69", "#09263d", "#1a445c", "#a8a09c", "#e88a6c"],
    "--near":  ["#081c2d", "#030d18", "#071a2b", "#152f44", "#20283b"],
    "--earth": ["#164868", "#0b2c45", "#1f4d66", "#1f4d66", "#1f4d66"],
    "--wall":  ["#1b4058", "#0b2438", "#133650", "#426475", "#7a5360"],
  };
  const AT = [1384, 1560, 1745, 1790, 1868];
  const rgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
  const [sky, ...land] = Object.entries(LAND).map(([name, list]) => [name, list.map(rgb)]);
  const between = (t) => {
    let i = 0;
    while (i < AT.length - 2 && t > AT[i + 1]) i++;
    return [i, span(t, AT[i], AT[i + 1])];
  };
  const wide = [[1384, 71, 39, 1, .2, -28], [1410, 80, 30, .5, .2, -26], [1446, 73, 33, .55, .2, -20], [1500, 72, 40, .86, .16, -18],
    [1575, 72, 38, .9, .3, -12], [1650, 72, 38, .9, .62, -6], [1712, 72, 38, .94, 1, 0], [1742, 72, 38, .94, 1, 0], [1792, 40, 88, .7, 1, 10], [1890, 8, 120, .5, 1, 12]];
  const slim = [[1384, 82, 16, .42, .2, -28], [1410, 86, 15, .3, .2, -26], [1446, 50, 45, .5, .2, -20], [1500, 62, 45, .74, .16, -18],
    [1575, 62, 45, .74, .3, -12], [1650, 62, 45, .74, .62, -6], [1712, 62, 45, .76, 1, 0], [1742, 62, 45, .76, 1, 0], [1792, 30, 88, .6, 1, 10], [1890, 8, 120, .5, 1, 12]];

  const scene = $(".scene"), skies = $$(".sky"), moon = $(".moon"), phase = $("#phase"), header = $("header"), stars = $(".stars"), sun = $(".sun");
  const windows = $$(".w").map((el) => ({ el, on: +el.dataset.on, off: +(el.dataset.off ?? Infinity), again: +(el.dataset.again ?? Infinity) }));
  const lights = (t) => { for (const w of windows) w.el.classList.toggle("on", (t >= w.on && t < w.off) || t >= w.again); };
  const lit = (f) => {
    const r = 96, b = r * (1 - 2 * f);
    phase.setAttribute("d", `M0 ${-r}A${r} ${r} 0 0 1 0 ${r}A${Math.abs(b).toFixed(1)} ${r} 0 0 ${b > 0 ? 0 : 1} 0 ${-r}Z`);
  };
  lights(1384); lit(.2);

  const still = matchMedia("(prefers-reduced-motion: reduce), (orientation: landscape) and (max-height: 559px)");
  const sections = $$("[data-from]").map((el) => ({ el, from: +el.dataset.from, to: +el.dataset.to }));
  const [tree, term, crop, pan] = ["#tree", "#term", "#rows b", "#pan"].map($);
  const panImage = pan.querySelector("img"), typed = $("#typed"), command = typed.textContent;
  const steps = $$("#steps li"), caps = $$("#caps li"), leave = $(".window .copy"), pane = $("#homepane"), clock = $("#clock"), install = $("#install");
  const initialClock = clock.textContent;
  let points = [], veils = [], bar = 0, floors = [0, 0], tall = 0, disc = 0, arrival = 0, view = 0, width = 0, termWidth = 0, panImageWidth = 0, panImageHeight = 0, panWidth = 0, panHeight = 0, narrow = false, home = null, queued = false, frame = 0, tint = -1, veil = "", live = false;

  const measure = () => {
    if (!live) return;
    view = innerHeight; width = innerWidth; narrow = width <= 800; bar = header.offsetHeight;
    points = []; veils = [];
    for (const s of sections) {
      s.top = s.el.getBoundingClientRect().top + scrollY;
      s.end = s.top + Math.max(1, s.el.offsetHeight - view);
      points.push([s.top, s.from], [s.end, s.to]);
      const box = s.el.querySelector(".stage") ?? s.el, inset = parseFloat(getComputedStyle(box).paddingTop) || 0;
      veils.push([s.end + Math.max(8, inset - bar - 8), s.end + view]);
    }
    const bottom = (el) => {
      let reach = el.offsetHeight;
      for (; el && !el.classList.contains("stage"); el = el.offsetParent) reach += el.offsetTop;
      return reach;
    };
    floors = narrow ? [bottom(leave), Math.max(...steps.map((el) => bottom(el.querySelector("p"))))] : [0, 0];
    const p = pane.getBoundingClientRect(), base = scene.getBoundingClientRect();
    tall = base.height; disc = moon.clientHeight * 96 / 260;
    arrival = install.getBoundingClientRect().top + scrollY - 60;
    home = { x: p.left - base.left, y: p.top - base.top, w: p.width };
    termWidth = term.offsetWidth;
    panImageWidth = panImage.offsetWidth;
    panImageHeight = panImage.offsetHeight;
    panWidth = pan.clientWidth;
    panHeight = pan.clientHeight;
    tint = -1; draw();
  };
  const timeAt = (y) => {
    for (let i = 1; i < points.length; i++) if (y < points[i][0]) return mix(points[i - 1][1], points[i][1], span(y, points[i - 1][0], points[i][0]));
    return points.at(-1)[1];
  };
  const only = (list, index) => list.forEach((el, i) => el.classList.toggle("on", i === index));

  const draw = () => {
    queued = false;
    frame = 0;
    if (!live) return;
    const y = scrollY, t = timeAt(y), at = (i) => span(y, sections[i].top, sections[i].end);
    const [k, part] = between(t);
    skies.forEach((el, i) => { el.style.opacity = i <= k ? 1 : i === k + 1 ? part : 0; });
    const step = Math.round((k + part) * 60);
    if (step !== tint) {
      tint = step;
      const from = Math.min(AT.length - 2, Math.floor(step / 60)), shade = step / 60 - from;
      const tone = (list) => `rgb(${list[from].map((c, i) => Math.round(mix(c, list[from + 1][i], shade)))})`;
      for (const [name, list] of land) scene.style.setProperty(name, tone(list));
      veil = tone(sky[1]);
    }
    stars.style.opacity = mix(.55, 1, span(t, 1390, 1500)) * (1 - span(t, 1745, 1778));
    sun.style.transform = `translateY(${mix(92, 44, ease(span(t, 1866, 1869)))}vh) scale(${1 + 6 * ease(span(t, 1868.6, 1871.4)) ** 2})`;
    const path = narrow ? slim : wide;
    let i = 0; while (i < path.length - 2 && t > path[i + 1][0]) i++;
    const q = ease(span(t, path[i][0], path[i + 1][0])), m = path[i].map((v, n) => mix(v, path[i + 1][n], q));
    const floor = mix(floors[0], floors[1], span(t, 1446, 1500)) * span(t, 1424, 1434) * (1 - span(t, 1742, 1765));
    const height = Math.max(m[2] * tall / 100, floor && floor + m[3] * disc + 10);
    moon.style.transform = `translate(${m[1]}vw,${height}px) rotate(${m[5]}deg) scale(${m[3]})`;
    moon.style.opacity = 1 - span(t, 1778, 1796);
    lit(m[4]); lights(t);
    const minutes = Math.floor(t) % 1440;
    clock.textContent = `${String(Math.floor(minutes / 60)).padStart(2, "0")}:${String(minutes % 60).padStart(2, "0")}`;
    const landed = y >= arrival, day = y > sections.at(-1).top - bar;
    root.classList.toggle("lightsky", t > 1768 && !landed);
    root.classList.toggle("under", day || veils.some(([from, to]) => y > from && y < to));
    header.style.setProperty("--sky", landed ? "var(--ink)" : day ? "var(--sun)" : veil);

    const a = at(1);
    typed.textContent = command.slice(0, Math.round(command.length * span(a, .04, .42)));
    tree.style.clipPath = `inset(0 0 ${100 - 100 * Math.ceil(span(a, .44, .8) * 9) / 9}% 0)`;

    const b = at(2), go = ease(span(b, .22, .56));
    const full = termWidth;
    if (full > 0 && home.w > 0) {
      const x0 = width / 2 - full / 2, y0 = view / 2 - full / 1.842 / 2;
      const ratio = home.w / full;
      const size = Math.exp(mix(0, Math.log(ratio), go));
      const travel = ratio === 1 ? go : (1 - size) / (1 - ratio);
      term.style.transform = `translate(${mix(x0, home.x, travel) - width / 2}px,${mix(y0, home.y, travel) - view / 2}px) scale(${size})`;
    }
    term.style.opacity = 1 - span(b, .55, .57);
    root.classList.toggle("dark", b > .62 && t < 1785);
    const c = ease(span(b, .58, .7));
    leave.style.opacity = c; leave.style.transform = `translateY(${mix(24, 0, c)}px)`;

    const f = at(3), s = f < .36 ? 0 : f < .68 ? 1 : 2;
    only(steps, s);
    crop.style.transform = `translateY(${[320, 120, 220][s]}%)`;

    const d = at(4), stop = d < .24 ? 0 : d < .47 ? 1 : d < .7 ? 2 : 3;
    only(caps, stop);
    const W = panImageWidth, H = panImageHeight, bw = panWidth, bh = panHeight;
    if (W > 0 && H > 0) {
      const fit = Math.min(bw / W, 1), zoom = narrow ? 1.05 : 1.75;
      const spots = [[0, 0, zoom], [0, .15, zoom], [.58, .345, narrow ? 1.05 : 2.35], [0, 0, narrow ? zoom : fit]];
      const marks = [[.16, .3], [.4, .53], [.62, .78]];
      let v = spots[0]; marks.forEach(([from, to], n) => { const e = ease(span(d, from, to)); v = v.map((value, j) => mix(value, spots[n + 1][j], e)); });
      const px = Math.min(v[0] * W * v[2], Math.max(0, W * v[2] - bw)), py = Math.min(v[1] * H * v[2], Math.max(0, H * v[2] - bh));
      panImage.style.transform = `translate(${-px}px,${-py}px) scale(${v[2]})`;
    }
  };
  const ask = () => { if (!queued) { queued = true; frame = requestAnimationFrame(draw); } };

  const resetStill = () => {
    for (const name of ["live", "lightsky", "under", "dark"]) root.classList.remove(name);
    for (const el of skies) el.style.removeProperty("opacity");
    for (const [name] of land) scene.style.removeProperty(name);
    stars.style.removeProperty("opacity");
    sun.style.removeProperty("transform");
    moon.style.removeProperty("transform");
    moon.style.removeProperty("opacity");
    header.style.removeProperty("--sky");
    clock.textContent = initialClock;
    typed.textContent = command;
    tree.style.removeProperty("clip-path");
    term.style.removeProperty("transform");
    term.style.removeProperty("opacity");
    leave.style.removeProperty("opacity");
    leave.style.removeProperty("transform");
    for (const el of steps) el.classList.remove("on");
    for (const el of caps) el.classList.remove("on");
    crop.style.removeProperty("transform");
    panImage.style.removeProperty("transform");
    tint = -1;
    veil = "";
    lights(1384);
    lit(.2);
  };

  const syncMode = () => {
    if (still.matches) {
      if (!live) return;
      live = false;
      if (queued) {
        cancelAnimationFrame(frame);
        queued = false;
        frame = 0;
      }
      removeEventListener("scroll", ask);
      removeEventListener("resize", measure);
      removeEventListener("load", measure);
      panImage.removeEventListener("load", measure);
      resetStill();
      return;
    }
    if (live) return;
    live = true;
    root.classList.add("live");
    addEventListener("scroll", ask, { passive: true });
    addEventListener("resize", measure);
    addEventListener("load", measure);
    panImage.addEventListener("load", measure);
    measure();
  };

  still.addEventListener("change", syncMode);
  document.fonts?.ready.then(() => { if (live) measure(); });
  syncMode();
}
