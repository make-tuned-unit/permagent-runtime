(function () {
  // Old snippets have no v. A second copy of this one returns here, before it
  // wraps history or sends anything.
  if (window.permagent && window.permagent.v) return;
  window.permagent = window.permagent || {};
  window.permagent.v = 3;
  var E = "__PERMAGENT_COLLECT_PATH__";
  // Per-site opt-ins, baked in by Permagent when it serves this snippet:
  // "frustration" (rage and dead clicks) and "identify". Absent means off.
  var O = "pa-opts:__PERMAGENT_OPTIONS__";
  var FR = O.indexOf("frustration") > 0;
  var ID = O.indexOf("identify") > 0;
  function now() { return Date.now(); }
  function safeReferrer() {
    try {
      var raw = document.referrer;
      if (!raw) return null;
      var u = new URL(raw);
      if (u.protocol !== "http:" && u.protocol !== "https:") return null;
      // On a full-page load from one of the site's own links document.referrer
      // is the site itself, which made every site its own top referral source.
      if (u.host === location.host) return null;
      u.username = "";
      u.password = "";
      u.search = "";
      u.hash = "";
      return u.toString();
    } catch (e) { return null; }
  }
  // First-party session id: sessionStorage, no cookie, never cross-site, gone
  // when the tab closes. visitor_hash rotates daily, so without this there is
  // no bounce rate, pages per session or entry page.
  var S = null;
  // identify(): the site's own hashed user id, for this tab only.
  var U = null;
  try {
    S = sessionStorage.getItem("_pa_sid");
    if (!S) {
      S = Math.random().toString(36).slice(2) + Date.now().toString(36);
      sessionStorage.setItem("_pa_sid", S);
    }
    if (ID) U = sessionStorage.getItem("_pa_uid");
  } catch (e) { /* private mode: sessions degrade, pageviews still count */ }
  // Only allowlisted params ever leave the browser. The server still stores the
  // path WITHOUT the query and extracts the same allowlist; this just keeps
  // ?email= and the like from ever being sent. Original encoded pairs are kept
  // as-is so nothing is re-encoded.
  function allowedQuery() {
    var kept = [];
    var parts = location.search.slice(1).split("&");
    for (var i = 0; i < parts.length; i++) {
      if (!parts[i]) continue;
      var key = parts[i].split("=")[0];
      try { key = decodeURIComponent(key.replace(/\+/g, " ")); } catch (e) {}
      if (/^(utm_[a-z0-9_]*|ref|gclid|fbclid)$/i.test(key)) kept.push(parts[i]);
    }
    return kept.length ? "?" + kept.join("&") : "";
  }
  function here() { return location.pathname + allowedQuery(); }
  // URLs, emails and number runs (phones, ids, cards) become placeholders in
  // error text and element labels. The server scrubs again with the same rules.
  function scrub(m) {
    return String(m == null ? "" : m)
      .replace(/[a-z][a-z0-9+.-]*:\/\/[^\s"'<>]*/gi, "<url>")
      .replace(/[^\s@"'<>(),;:]+@[^\s@"'<>(),;:]+/g, "<email>")
      .replace(/\+?\d[\d\s().\/-]{2,}\d/g, "#")
      .slice(0, 120);
  }
  // anon: telemetry never carries the user id. path: the page measured.
  function send(kind, name, props, ref, path, anon) {
    try {
      var d = props || null;
      if (U && !anon) {
        d = {};
        for (var k in props) if (Object.prototype.hasOwnProperty.call(props, k)) d[k] = props[k];
        if (d.user_id == null) d.user_id = U;
      }
      var o = { k: kind, p: path || here(), r: ref || null, n: name || null, d: d, s: S };
      if (navigator.webdriver) o.b = 1;
      var body = JSON.stringify(o);
      if (!(navigator.sendBeacon && navigator.sendBeacon(E, body))) {
        fetch(E, { method: "POST", body: body, keepalive: true }).catch(function () {});
      }
    } catch (e) { /* analytics never throws into the page */ }
  }
  function visible() { return document.visibilityState !== "hidden"; }
  function scrollPct() {
    var de = document.documentElement, b = document.body;
    var h = Math.max(de.scrollHeight, b ? b.scrollHeight : 0);
    var seen = (window.pageYOffset || de.scrollTop || 0) + (window.innerHeight || de.clientHeight || 0);
    return h > 0 ? Math.min(100, Math.round(seen / h * 100)) : 100;
  }
  // The page being measured: p path, a active ms, t visible since, m max
  // scroll %, e errors sent, c clicks sent, done once its engagement is sent.
  var pg = null;
  var vPath = null;
  function flush() {
    // One engagement event per page: at its first hide, or when an SPA leaves it.
    if (!pg || pg.done) return;
    pg.done = true;
    if (pg.t) pg.a += now() - pg.t;
    send("ev", "engagement", { active_ms: Math.min(pg.a, 1800000), scroll: pg.m }, null, pg.p, 1);
  }
  // Dedupe on pathname. React Router calls replaceState during mount, so
  // hooking both without this fires the initial pageview AND a second from the
  // wrapper — every figure permanently ~2x high, and plausible-looking.
  // Apps that sync filters into the URL via replaceState inflate much further.
  // Hooking only pushState is not the fix either: that misses Router
  // navigations and undercounts.
  var lastPath = null;
  // document.referrer keeps pointing at the ORIGINAL external referrer after a
  // client-side route change, so reporting it on every SPA navigation inflates
  // referrer counts. Send it once, on the first pageview of this page load.
  var sentRef = false;
  function pageview() {
    if (location.pathname === lastPath) return;
    lastPath = location.pathname;
    flush();
    var ref = sentRef ? null : safeReferrer();
    sentRef = true;
    // Viewport width, bucketed: never the exact size.
    var w = window.innerWidth || document.documentElement.clientWidth || 0;
    send("pv", null, { vw: w >= 1440 ? 1440 : w >= 1024 ? 1024 : w >= 768 ? 768 : 360 }, ref);
    pg = { p: here(), a: 0, t: visible() ? now() : 0, m: scrollPct(), e: 0, c: 0 };
    if (!vPath) vPath = pg.p;
  }
  // Chrome speculation-rules prerenders would otherwise count pages the visitor
  // never opened. Wait until the prerendered page is actually activated.
  if (document.prerendering) {
    document.addEventListener("prerenderingchange", pageview, { once: true });
  } else {
    pageview();
  }
  ["pushState", "replaceState"].forEach(function (m) {
    var orig = history[m];
    // Analytics must never break navigation: swallow errors, keep the original
    // method's return value.
    history[m] = function () { var r = orig.apply(this, arguments); try { pageview(); } catch (e) {} return r; };
  });
  addEventListener("popstate", pageview);
  // A bfcache-restored page never re-runs scripts, so without this the return
  // visit is invisible.
  addEventListener("pageshow", function (e) { if (e.persisted) { lastPath = null; pageview(); } });
  addEventListener("scroll", function () {
    if (pg && !pg.done) pg.m = Math.max(pg.m, scrollPct());
  }, { passive: true });

  // Core Web Vitals, no library: LCP; INP (worst interaction, one outlier
  // ignored per 50); CLS (largest burst of shifts <1 s apart within 5 s). Sent
  // once, at the first hide, for the page the document loaded on.
  var lcp = null, cls = 0, win = 0, w0 = 0, w1 = 0, slow = {}, nInt = 0, vSent = false;
  var PO = window.PerformanceObserver;
  var T = (PO && PO.supportedEntryTypes) || [];
  function observe(type, cb, opts) {
    if (T.indexOf(type) < 0) return;
    try {
      opts = opts || {};
      opts.type = type;
      opts.buffered = true;
      new PO(function (list) {
        var es = list.getEntries();
        for (var i = 0; i < es.length; i++) cb(es[i]);
      }).observe(opts);
    } catch (e) {}
  }
  observe("largest-contentful-paint", function (x) { lcp = x.startTime; });
  observe("layout-shift", function (x) {
    if (x.hadRecentInput) return;
    if (win && x.startTime - w1 < 1000 && x.startTime - w0 < 5000) win += x.value;
    else { win = x.value; w0 = x.startTime; }
    w1 = x.startTime;
    if (win > cls) cls = win;
  });
  observe("event", function (x) {
    if (!x.interactionId) return;
    if (!(x.interactionId in slow)) nInt++;
    if (!(slow[x.interactionId] >= x.duration)) slow[x.interactionId] = x.duration;
  }, { durationThreshold: 40 });
  function vitals() {
    if (vSent || !vPath) return;
    vSent = true;
    var d = {}, any = 0, ds = [], k;
    var nav = performance.getEntriesByType ? performance.getEntriesByType("navigation")[0] : null;
    if (lcp != null) { d.lcp = Math.round(Math.max(lcp - ((nav && nav.activationStart) || 0), 0)); any = 1; }
    for (k in slow) ds.push(slow[k]);
    if (ds.length) {
      ds.sort(function (a, b) { return b - a; });
      d.inp = Math.round(ds[Math.min(ds.length - 1, Math.floor((performance.interactionCount || nInt) / 50))]);
      any = 1;
    }
    if (T.indexOf("layout-shift") >= 0) { d.cls = Math.round(cls * 1000) / 1000; any = 1; }
    if (any) send("ev", "web_vitals", d, null, vPath, 1);
  }
  function hide() { flush(); try { vitals(); } catch (e) {} }
  addEventListener("pagehide", hide);
  document.addEventListener("visibilitychange", function () {
    if (!visible()) hide();
    else if (pg && !pg.done && !pg.t) pg.t = now();
  });

  // Uncaught errors and unhandled rejections, scrubbed, at most 3 per page.
  function jsError(msg, file, line) {
    if (!pg || pg.e >= 3) return;
    pg.e++;
    var f = String(file || "").split(/[?#]/)[0];
    send("ev", "js_error", {
      msg: scrub(msg),
      file: f === location.href.split(/[?#]/)[0] ? "inline" : scrub(f.split("/").pop()).slice(0, 64),
      line: +line || 0
    }, null, null, 1);
  }
  addEventListener("error", function (e) { if (e && e.message) jsError(e.message, e.filename, e.lineno); });
  addEventListener("unhandledrejection", function (e) {
    var r = e && e.reason;
    jsError(r && r.message ? r.message : r, "promise", 0);
  });

  // Second argument is a FLAT object of string/number/boolean properties, e.g.
  // permagent.event("list_item_added", { source: "deals", store: "sobeys" }).
  // Nested values are dropped server-side because they cannot be grouped by.
  window.permagent.event = function (name, props) { send("ev", name, props, null); };

  // Opt-in: permagent.identify(siteHashedUserId) adds user_id to this tab's
  // later pageviews and events; identify(null) forgets it. Raw PII (an email,
  // a phone or card number) is refused here and on the server.
  window.permagent.identify = function (id) {
    if (!ID) return false;
    if (id == null || id === "") {
      U = null;
      try { sessionStorage.removeItem("_pa_uid"); } catch (e) {}
      return true;
    }
    id = String(id).slice(0, 128);
    if (/@|^\d{7,}$/.test(id) || /^\d{7,19}$/.test(id.replace(/[\s().+-]/g, ""))) return false;
    U = id;
    try { sessionStorage.setItem("_pa_uid", id); } catch (e) {}
    return true;
  };

  // Opt-in, conservative autocapture: permagent.autocapture() turns on
  // outbound link clicks. Deliberately not on by default — it manufactures
  // events the site never asked for. Opted-in sites also get rage clicks (3+
  // within 1 s and 30 px) and dead clicks (nothing interactive, no navigation
  // or DOM change within 1 s), named by tag + aria-label/data-*, never text.
  var AC = 0, listening = 0, rc = null;
  var ACTIVE = "a,button,input,select,textarea,label,summary,option,video,audio,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[onclick],[contenteditable]";
  function describe(el) {
    var tag = el.tagName.toLowerCase(), a = el.getAttribute("aria-label"), i, at;
    if (a) return (tag + '[aria-label="' + scrub(a) + '"]').slice(0, 96);
    for (i = 0; i < el.attributes.length; i++) {
      at = el.attributes[i];
      if (at.name.indexOf("data-") === 0) return (tag + "[" + at.name + '="' + scrub(at.value) + '"]').slice(0, 96);
    }
    return tag;
  }
  function frustration(e) {
    var t = e.target, ts = now();
    if (!t || t.nodeType !== 1 || !pg || pg.c >= 10) return;
    if (rc && ts - rc.t < 1000 && Math.abs(e.clientX - rc.x) < 30 && Math.abs(e.clientY - rc.y) < 30) {
      if (++rc.n === 3) { pg.c++; send("ev", "rage_click", { el: describe(rc.el) }, null, null, 1); }
    } else {
      rc = { n: 1, t: ts, x: e.clientX, y: e.clientY, el: t };
    }
    if (!t.closest || t.closest(ACTIVE) || !window.MutationObserver) return;
    var href = location.href, changed = 0, mo = new MutationObserver(function () { changed = 1; });
    mo.observe(document.documentElement, { childList: true, subtree: true, attributes: true, characterData: true });
    setTimeout(function () {
      mo.disconnect();
      if (!changed && location.href === href && pg && pg.c < 10) {
        pg.c++;
        send("ev", "dead_click", { el: describe(t) }, null, null, 1);
      }
    }, 1000);
  }
  function clicks() {
    if (listening) return;
    listening = 1;
    addEventListener("click", function (e) {
      try {
        if (FR) frustration(e);
        if (!AC) return;
        var a = e.target && e.target.closest && e.target.closest("a[href]");
        if (!a) return;
        var url = new URL(a.href, location.href);
        if (url.host === location.host) return;
        send("ev", "outbound_click", { host: url.host, href: url.href.slice(0, 256) }, null);
      } catch (err) {}
    }, true);
  }
  window.permagent.autocapture = function () {
    AC = 1;
    window.permagent._ac = true;
    clicks();
  };
  if (FR) clicks();
})();
