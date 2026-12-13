(function () {
  "use strict";

  var copyBtn = document.getElementById("copy-btn");
  var installCmd = document.getElementById("install-cmd");
  var copyStatus = document.getElementById("copy-status");
  var resetTimer = null;

  function setCopiedState() {
    if (!copyBtn) {
      return;
    }
    copyBtn.textContent = "Copied";
    if (copyStatus) {
      copyStatus.textContent = "Copied install command to clipboard.";
    }
    if (resetTimer !== null) {
      window.clearTimeout(resetTimer);
    }
    resetTimer = window.setTimeout(function () {
      copyBtn.textContent = "Copy";
      if (copyStatus) {
        copyStatus.textContent = "";
      }
      resetTimer = null;
    }, 1800);
  }

  function fallbackCopy(text) {
    var textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    try {
      if (document.execCommand("copy")) {
        setCopiedState();
      } else if (copyStatus) {
        copyStatus.textContent = "Select and copy the command manually.";
      }
    } catch (_err) {
      if (copyStatus) {
        copyStatus.textContent = "Select and copy the command manually.";
      }
    } finally {
      document.body.removeChild(textarea);
    }
  }

  if (copyBtn && installCmd) {
    copyBtn.addEventListener("click", function () {
      var text = installCmd.textContent.trim();
      if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
        navigator.clipboard.writeText(text).then(setCopiedState, function () {
          fallbackCopy(text);
        });
      } else {
        fallbackCopy(text);
      }
    });
  }

  var modes = {
    Normal: {
      description:
        "lune has the keys in the sidebar and on views. Move between panes, jump with flash labels, or open the command menu and palette.",
      keys: ["Esc", "Space", "Super k", "s"]
    },
    Insert: {
      description:
        "The focused terminal has the keys. lune takes only Esc, Ctrl g, image paste (Ctrl v), dictation (Alt r), read aloud (Alt u), and Super chords.",
      keys: ["Esc Esc", "Ctrl v", "Alt r", "Alt u"]
    },
    Locked: {
      description:
        "Per-view passthrough so the running program receives every Esc and shortcut, except Ctrl g and Super chords.",
      keys: ["Ctrl g", "Super k", "Super j", "Super o"]
    },
    Visual: {
      description:
        "Move a cursor through terminal scrollback, select by character or line, and yank the selection over OSC52.",
      keys: ["v", "V", "y", "Esc"]
    }
  };

  var tabs = Array.prototype.slice.call(document.querySelectorAll(".mode-tab"));
  var panel = document.getElementById("mode-panel");
  var descriptionEl = document.getElementById("mode-description");
  var keysEl = document.getElementById("mode-keys");

  function selectMode(tab, shouldFocus) {
    var modeName = tab.getAttribute("data-mode");
    var modeData = modes[modeName];
    if (!modeData) {
      return;
    }

    tabs.forEach(function (t) {
      var isSelected = t === tab;
      t.classList.toggle("is-active", isSelected);
      t.setAttribute("aria-selected", isSelected ? "true" : "false");
      t.setAttribute("tabindex", isSelected ? "0" : "-1");
    });

    if (panel) {
      panel.setAttribute("aria-labelledby", tab.id);
    }

    if (descriptionEl) {
      descriptionEl.textContent = modeData.description;
    }

    if (keysEl) {
      while (keysEl.firstChild) {
        keysEl.removeChild(keysEl.firstChild);
      }
      modeData.keys.forEach(function (keyLabel) {
        var kbd = document.createElement("kbd");
        kbd.textContent = keyLabel;
        keysEl.appendChild(kbd);
      });
    }

    if (shouldFocus) {
      tab.focus();
    }
  }

  tabs.forEach(function (tab, index) {
    tab.addEventListener("click", function () {
      selectMode(tab, false);
    });

    tab.addEventListener("keydown", function (event) {
      var nextIndex = null;
      if (event.key === "ArrowRight") {
        nextIndex = (index + 1) % tabs.length;
      } else if (event.key === "ArrowLeft") {
        nextIndex = (index - 1 + tabs.length) % tabs.length;
      } else if (event.key === "Home") {
        nextIndex = 0;
      } else if (event.key === "End") {
        nextIndex = tabs.length - 1;
      }

      if (nextIndex !== null) {
        event.preventDefault();
        selectMode(tabs[nextIndex], true);
      }
    });
  });
})();
