(function () {
  "use strict";

  const COPY_RESET_DELAY_MS = 1800;
  const MODE_TAB_COUNT = 4;

  const COPY_STATES = Object.freeze({
    idle: Object.freeze({
      label: "Copy",
      ariaLabel: "Copy Nix install command",
      announcement: ""
    }),
    copied: Object.freeze({
      label: "Copied",
      ariaLabel: "Copied Nix install command",
      announcement: "Copied install command to clipboard."
    }),
    failed: Object.freeze({
      label: "Failed",
      ariaLabel: "Failed to copy Nix install command",
      announcement: "Select and copy the command manually."
    })
  });

  function assert(condition, message) {
    if (!condition) {
      throw new Error("lune site: " + message);
    }
  }

  function requireElementById(elementId) {
    assert(typeof elementId === "string", "elementId must be a string");
    assert(elementId.length > 0, "elementId must be non-empty");
    const element = document.getElementById(elementId);
    assert(element !== null, "missing required element #" + elementId);
    return element;
  }

  function applyCopyState(control, stateName) {
    assert(control !== null, "copy control must be non-null");
    assert(typeof control === "object", "copy control must be an object");
    assert(Object.prototype.hasOwnProperty.call(COPY_STATES, stateName), "unknown copy state: " + stateName);

    const state = COPY_STATES[stateName];
    if (control.resetTimerId !== null) {
      window.clearTimeout(control.resetTimerId);
      control.resetTimerId = null;
    }

    control.button.textContent = state.label;
    control.button.setAttribute("aria-label", state.ariaLabel);
    control.status.textContent = state.announcement;
    assert(control.button.textContent === state.label, "copy button label mismatch");
    assert(control.button.getAttribute("aria-label") === state.ariaLabel, "copy button aria-label mismatch");
    assert(control.button.getAttribute("aria-label").startsWith(state.label), "copy button aria-label must start with visible label");

    if (stateName === "idle") {
      assert(control.resetTimerId === null, "idle copy state must not hold a timer");
    } else {
      control.resetTimerId = window.setTimeout(function () {
        control.resetTimerId = null;
        applyCopyState(control, "idle");
      }, COPY_RESET_DELAY_MS);
      assert(control.resetTimerId !== null, "non-idle copy state must hold a timer");
    }
  }

  function copyWithFallback(text) {
    assert(typeof text === "string", "copy text must be a string");
    assert(text.length > 0, "copy text must be non-empty");
    assert(document.body !== null, "document.body must exist");

    const previousFocus = document.activeElement;

    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.setAttribute("aria-hidden", "true");
    textarea.style.position = "fixed";
    textarea.style.top = "0";
    textarea.style.left = "0";
    textarea.style.width = "1px";
    textarea.style.height = "1px";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);

    let copied = false;
    try {
      textarea.focus({ preventScroll: true });
      textarea.select();
      textarea.setSelectionRange(0, text.length);
      copied = document.execCommand("copy") === true;
    } catch (_error) {
      copied = false;
    } finally {
      document.body.removeChild(textarea);
      if (previousFocus && previousFocus.isConnected && typeof previousFocus.focus === "function") {
        previousFocus.focus({ preventScroll: true });
      }
    }

    return copied;
  }

  function copyInstallCommand(control) {
    assert(control !== null, "copy control must be non-null");
    assert(typeof control === "object", "copy control must be an object");
    const commandText = control.command.textContent.trim();
    assert(commandText.length > 0, "install command must be non-empty");

    const handleFallback = function () {
      const copied = copyWithFallback(commandText);
      applyCopyState(control, copied ? "copied" : "failed");
    };

    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      navigator.clipboard.writeText(commandText).then(function () {
        applyCopyState(control, "copied");
      }, handleFallback);
    } else {
      handleFallback();
    }
  }

  function bindCopyControl() {
    const control = {
      button: requireElementById("copy-btn"),
      command: requireElementById("install-cmd"),
      status: requireElementById("copy-status"),
      resetTimerId: null
    };

    assert(control.command.textContent.trim().length > 0, "install command text must be non-empty");
    assert(control.button.textContent === COPY_STATES.idle.label, "copy button must start in idle state");
    assert(control.button.getAttribute("aria-label") === COPY_STATES.idle.ariaLabel, "copy button aria-label must start in idle state");

    control.button.addEventListener("click", function () {
      copyInstallCommand(control);
    });
  }

  function resolveModeEntries() {
    const tabs = Array.prototype.slice.call(document.querySelectorAll(".mode-tab"));
    assert(tabs.length === MODE_TAB_COUNT, "expected " + MODE_TAB_COUNT + " mode tabs");

    const seenTabIds = new Set();
    const seenPanelIds = new Set();
    const entries = [];
    let selectedCount = 0;

    for (let index = 0; index < MODE_TAB_COUNT; index += 1) {
      const tab = tabs[index];
      const tabId = tab.id;
      const panelId = tab.getAttribute("aria-controls");
      assert(tabId.length > 0, "mode tab must have a non-empty id");
      assert(!seenTabIds.has(tabId), "duplicate mode tab id: " + tabId);
      seenTabIds.add(tabId);

      assert(panelId !== null, "mode tab must set aria-controls");
      assert(panelId.length > 0, "mode tab aria-controls must be non-empty");
      assert(!seenPanelIds.has(panelId), "duplicate mode panel id: " + panelId);
      seenPanelIds.add(panelId);

      const panel = requireElementById(panelId);
      assert(panel.getAttribute("role") === "tabpanel", "controlled element must have role=tabpanel");
      assert(panel.getAttribute("aria-labelledby") === tabId, "panel aria-labelledby must match tab id");

      const isSelected = tab.getAttribute("aria-selected") === "true";
      assert(panel.hidden !== isSelected, "initial panel visibility must match tab aria-selected");
      if (isSelected) {
        selectedCount += 1;
      }

      entries.push(Object.freeze({ tab: tab, panel: panel }));
    }

    assert(selectedCount === 1, "exactly one mode tab must start selected");
    assert(entries.length === MODE_TAB_COUNT, "resolved mode entries count mismatch");
    return Object.freeze(entries);
  }

  function activateModeTab(entries, targetIndex, shouldFocus) {
    assert(entries.length === MODE_TAB_COUNT, "mode entries length must equal MODE_TAB_COUNT");
    assert(Number.isInteger(targetIndex), "targetIndex must be an integer");
    assert(targetIndex >= 0, "targetIndex must be non-negative");
    assert(targetIndex < MODE_TAB_COUNT, "targetIndex must be below MODE_TAB_COUNT");
    assert(typeof shouldFocus === "boolean", "shouldFocus must be a boolean");

    let activeCount = 0;
    for (let index = 0; index < MODE_TAB_COUNT; index += 1) {
      const entry = entries[index];
      const isSelected = index === targetIndex;
      entry.tab.setAttribute("aria-selected", isSelected ? "true" : "false");
      entry.tab.setAttribute("tabindex", isSelected ? "0" : "-1");
      entry.panel.hidden = !isSelected;
      if (isSelected) {
        activeCount += 1;
      }
    }

    assert(activeCount === 1, "exactly one mode tab must be active after transition");

    if (shouldFocus) {
      entries[targetIndex].tab.focus();
    }
  }

  function nextModeIndex(currentIndex, key) {
    assert(Number.isInteger(currentIndex), "currentIndex must be an integer");
    assert(currentIndex >= 0, "currentIndex must be non-negative");
    assert(currentIndex < MODE_TAB_COUNT, "currentIndex must be below MODE_TAB_COUNT");
    assert(typeof key === "string", "key must be a string");

    if (key === "ArrowRight") {
      return (currentIndex + 1) % MODE_TAB_COUNT;
    }
    if (key === "ArrowLeft") {
      return (currentIndex - 1 + MODE_TAB_COUNT) % MODE_TAB_COUNT;
    }
    if (key === "Home") {
      return 0;
    }
    if (key === "End") {
      return MODE_TAB_COUNT - 1;
    }
    return null;
  }

  function bindModeTabs() {
    const entries = resolveModeEntries();
    assert(entries.length === MODE_TAB_COUNT, "bound mode entries must equal MODE_TAB_COUNT");

    for (let index = 0; index < MODE_TAB_COUNT; index += 1) {
      const entry = entries[index];
      entry.tab.addEventListener("click", function () {
        activateModeTab(entries, index, false);
      });

      entry.tab.addEventListener("keydown", function (event) {
        const targetIndex = nextModeIndex(index, event.key);
        if (targetIndex !== null) {
          event.preventDefault();
          activateModeTab(entries, targetIndex, true);
        }
      });
    }
  }

  bindCopyControl();
  bindModeTabs();
})();
