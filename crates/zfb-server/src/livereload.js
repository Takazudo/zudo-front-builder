// zfb-server live-reload client.
//
// Subscribes to the WebSocket at <base>/__zfb/reload/ws (the prefix is
// derived from this script's own src at load time) and reacts to three
// event types:
//
//   - "page":    full document reload (location.reload()).
//   - "css":     hot-swap every <link rel="stylesheet"> by setting its
//                ?v=<timestamp> cache-busting query parameter, keeping
//                every other parameter and the fragment.
//   - "islands": dynamic import the named bundle URL and re-run the
//                hydration runtime so the affected component swaps in
//                place. Payload is a JSON object {component, bundleUrl}.
//   - "error":   show the open rebuild failures over the page (cli-4).
//                Payload is {messages: [string]}.
//   - "clear":   every failure is fixed; remove the overlay.
//
// WebSockets keep long-lived reload traffic out of the browser's small
// HTTP/1.1 connection pool, which is shared by every tab on this origin.
(function () {
  if (typeof window === "undefined" || typeof WebSocket === "undefined") {
    return;
  }
  // Derive the stream URL from this script's own src. The injected
  // <script src> IS base-prefix-aware (inject.rs livereload_tag emits
  // <base>/__zfb/livereload.js), so swapping the filename keeps the WebSocket
  // endpoint under the same mount prefix. Hardcoding "/__zfb/reload"
  // here would 404 against a dev server configured with `base` — the
  // unprefixed literal below remains only as a no-prefix fallback for
  // contexts where document.currentScript is unavailable.
  var streamUrl = "/__zfb/reload";
  var cs = document.currentScript;
  if (cs && cs.src) {
    var m = cs.src.match(/^(.*)\/__zfb\/livereload\.js(\?.*)?$/);
    if (m) {
      streamUrl = m[1] + "/__zfb/reload";
    }
  }
  var socketUrl = new URL(streamUrl + "/ws", window.location.href);
  socketUrl.protocol = socketUrl.protocol === "https:" ? "wss:" : "ws:";
  var src = null;
  var retryTimer = null;
  var retryDelay = 1000;
  var suspended = false;

  // Replace every `v` pair of a "?a=1&v=old" search string with one
  // `v=<ts>` at the first one's position (appended when absent), leaving all
  // other pairs byte-for-byte.
  function withCacheBuster(search, ts) {
    var pairs = search.replace(/^\?/, "").split("&");
    var out = [];
    var placed = false;
    for (var i = 0; i < pairs.length; i++) {
      var pair = pairs[i];
      if (pair === "") continue;
      var key = pair.split("=")[0];
      var decoded;
      try {
        decoded = decodeURIComponent(key.replace(/\+/g, " "));
      } catch (e) {
        decoded = key;
      }
      if (decoded === "v") {
        if (!placed) out.push("v=" + ts);
        placed = true;
      } else {
        out.push(pair);
      }
    }
    if (!placed) out.push("v=" + ts);
    return "?" + out.join("&");
  }

  // cli-4: the rebuild failures, drawn in a shadow root so the page's
  // own DOM (island state, form input) and CSS stay untouched. Text goes in
  // through textContent only. Styles are set through the CSSOM, which a page
  // CSP that blocks inline styles does not stop; without them the text is
  // still plain, readable markup.
  var overlay = null;
  var dismissed = null;

  function styled(el, props) {
    for (var key in props) {
      if (Object.prototype.hasOwnProperty.call(props, key)) {
        el.style.setProperty(key, props[key]);
      }
    }
    return el;
  }

  function removeOverlay() {
    if (overlay) {
      overlay.host.remove();
      document.removeEventListener("keydown", overlay.onKey, true);
      overlay = null;
    }
  }

  function showErrors(messages) {
    // The dev 500 page already shows its error, and there is no last good
    // build below it (#5350); it reloads once a rebuild fixes it.
    if (document.body && document.body.hasAttribute("data-zfb-dev-render-error")) return;
    var key = JSON.stringify(messages);
    if (key === dismissed || (overlay && overlay.key === key)) return;
    removeOverlay();
    var host = document.createElement("zfb-dev-errors");
    var root = host.attachShadow ? host.attachShadow({ mode: "open" }) : host;
    var panel = styled(document.createElement("div"), {
      position: "fixed",
      inset: "0",
      "z-index": "2147483647",
      overflow: "auto",
      padding: "24px",
      background: "rgba(24, 24, 27, 0.94)",
      color: "#fafafa",
      font: "14px/1.5 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
    });
    panel.setAttribute("role", "alert");
    panel.setAttribute("aria-live", "assertive");
    var title = styled(document.createElement("h2"), {
      margin: "0 0 12px",
      font: "600 16px/1.4 system-ui, sans-serif",
      color: "#fca5a5",
    });
    title.textContent =
      messages.length === 1
        ? "zfb dev: the last rebuild failed"
        : "zfb dev: " + messages.length + " rebuild failures";
    var close = styled(document.createElement("button"), {
      float: "right",
      font: "14px system-ui, sans-serif",
      padding: "4px 12px",
      cursor: "pointer",
    });
    close.type = "button";
    close.textContent = "Close (Esc)";
    panel.appendChild(close);
    panel.appendChild(title);
    for (var i = 0; i < messages.length; i++) {
      var pre = styled(document.createElement("pre"), {
        margin: "0 0 16px",
        padding: "12px",
        "white-space": "pre-wrap",
        "overflow-wrap": "anywhere",
        background: "rgba(0, 0, 0, 0.35)",
        "border-left": "3px solid #f87171",
      });
      pre.textContent = String(messages[i]);
      panel.appendChild(pre);
    }
    var note = styled(document.createElement("p"), {
      margin: "0",
      font: "13px system-ui, sans-serif",
      color: "#d4d4d8",
    });
    note.textContent = "The page below is the last good build. Fix the error and save.";
    panel.appendChild(note);
    root.appendChild(panel);
    function dismiss() {
      dismissed = key;
      removeOverlay();
    }
    function onKey(ev) {
      if (ev.key === "Escape") dismiss();
    }
    close.addEventListener("click", dismiss);
    document.addEventListener("keydown", onKey, true);
    (document.body || document.documentElement).appendChild(host);
    overlay = { host: host, key: key, onKey: onKey };
  }

  var handlers = {
    error: function (ev) {
      var payload;
      try {
        payload = JSON.parse(ev.data || "{}");
      } catch (e) {
        return;
      }
      if (payload && payload.messages && payload.messages.length) {
        showErrors(payload.messages);
      }
    },
    clear: function () {
      dismissed = null;
      removeOverlay();
    },
    page: function () {
      window.location.reload();
    },
    css: function () {
      var ts = String(Date.now());
      var links = document.querySelectorAll('link[rel="stylesheet"]');
      for (var i = 0; i < links.length; i++) {
        var link = links[i];
        var href = link.getAttribute("href");
        if (!href) continue;
        // Resolve against document.baseURI (honors <base>) and replace only
        // the `v` cache-buster: every other query pair keeps its exact bytes
        // (a valueless flag, `%20` vs `+`, font family/display), the fragment
        // is kept, and `v` lands in the request query, never in a fragment.
        try {
          var url = new URL(href, document.baseURI);
          url.search = withCacheBuster(url.search, ts);
          link.setAttribute("href", url.href);
        } catch (e) {
          if (typeof console !== "undefined" && console.warn) {
            console.warn("[zfb] livereload: skipping stylesheet with invalid href", href);
          }
        }
      }
    },
    // Wire contract: component="" means "bundle changed, unknown components;
    // reload the whole bundle by re-importing bundleUrl". Must NOT short-circuit on empty component.
    islands: function (ev) {
      var payload;
      try {
        payload = JSON.parse(ev.data || "{}");
      } catch (e) {
        if (typeof console !== "undefined" && console.warn) {
          console.warn("[zfb] livereload: invalid islands payload", ev.data);
        }
        return;
      }
      var url = payload && payload.bundleUrl;
      if (!url) return;
      // Bust any module cache by appending a timestamp; the host page's
      // islands runtime re-runs
      // on import so re-importing the bundle re-hydrates the component
      // without a full page reload.
      var ts = String(Date.now());
      var swapUrl = url + (url.indexOf("?") >= 0 ? "&" : "?") + "v=" + ts;
      if (typeof window.__zfbIslandsReload === "function") {
        // Test/host hook so the runtime can intercept the swap-import
        // (e.g. to coordinate state preservation). When absent we fall
        // back to a plain dynamic import which re-runs the bundle's
        // top-level hydration calls.
        try {
          window.__zfbIslandsReload(payload.component, swapUrl);
          return;
        } catch (e) {
          if (typeof console !== "undefined" && console.warn) {
            console.warn("[zfb] livereload: islands hook threw", e);
          }
        }
      }
      // Dynamic import — valid in classic scripts in all evergreen browsers
      // (ES2020). No new Function wrapper needed; this file is served as-is
      // via include_str! with no bundler or parser pass that would reject it.
      // import() failures arrive as a rejected promise, not a sync throw —
      // a .catch() is required or the warning below would never fire.
      import(swapUrl).catch(function (e) {
        if (typeof console !== "undefined" && console.warn) {
          console.warn("[zfb] livereload: dynamic import failed", e);
        }
      });
    },
  };

  function connect() {
    if (suspended || src) return;
    var socket = new WebSocket(socketUrl.href);
    src = socket;
    socket.addEventListener("open", function () {
      if (src !== socket) return;
      retryDelay = 1000;
      // A (re)connected server sends its open failures first; one that
      // restarted has none, so an overlay from before must not stay.
      removeOverlay();
    });
    socket.addEventListener("message", function (ev) {
      if (src !== socket) return;
      var message;
      try {
        message = JSON.parse(ev.data);
      } catch (e) {
        return;
      }
      if (message && Object.prototype.hasOwnProperty.call(handlers, message.event)) {
        handlers[message.event]({ data: message.data });
      }
    });
    socket.addEventListener("close", function () {
      if (src !== socket) return;
      src = null;
      if (suspended) return;
      retryTimer = setTimeout(function () {
        retryTimer = null;
        connect();
      }, retryDelay);
      retryDelay = Math.min(retryDelay * 2, 10000);
    });
    socket.addEventListener("error", function (ev) {
      // A failed WebSocket also emits close, which schedules the retry.
      if (typeof console !== "undefined" && console.warn) {
        console.warn("[zfb] livereload: connection error", ev);
      }
    });
  }

  connect();
  window.addEventListener("pagehide", function () {
    suspended = true;
    clearTimeout(retryTimer);
    retryTimer = null;
    if (src) {
      var socket = src;
      src = null;
      socket.close();
    }
  });
  window.addEventListener("pageshow", function (ev) {
    if (ev.persisted) {
      suspended = false;
      connect();
    }
  });
})();
