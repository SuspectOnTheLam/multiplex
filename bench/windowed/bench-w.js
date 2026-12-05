// bench-w.js — windowed-tier (W) page probe, injected at document start into the
// app page of each Electron contestant (CDP Page.addScriptToEvaluateOnNewDocument).
// Every API returns plain JSON; times are epoch ms (performance.timeOrigin +
// performance.now()), so the harness can subtract its own exec timestamp.
//
// "painted" = first rAF callback after the DOM condition held, then a
// setTimeout(0) (runs after that frame's style/layout/paint commit). The same
// rule is used for landmarks, composer echo, diff cards and stream stamps, in
// both engines, so the comparison is like for like.
(() => {
  "use strict";
  if (window.top !== window) return;
  if (window.__mxW) return;
  const cfg = Object.assign({}, window.__MXW_CFG || {});
  const epoch = () => performance.timeOrigin + performance.now();
  const nativeRaf = window.requestAnimationFrame.bind(window);
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const nextPaint = () =>
    new Promise((resolve) =>
      nativeRaf(() => setTimeout(() => resolve(epoch()), 0)),
    );
  // next frame, or 250 ms if no frame comes (keeps wait loops' own timeouts working when the
  // main thread is saturated); not used by the frame recorder or the scroll driver
  const tickOrTimeout = () =>
    new Promise((resolve) => {
      let done = false;
      const fin = () => {
        if (!done) {
          done = true;
          resolve();
        }
      };
      nativeRaf(fin);
      setTimeout(fin, 250);
    });
  const round = (x, d = 2) =>
    Number.isFinite(x) ? Math.round(x * 10 ** d) / 10 ** d : null;

  const SEL = Object.assign(
    {
      sidebarRow: "[data-sidebar-thread-id]",
      composer:
        "[data-promptbox] [contenteditable='true'], #thread-detail-follow-up-composer [contenteditable='true']",
      timelineRow: "[data-timeline-row-id]",
      diffCard: "[data-index]",
      diffSummary: "[data-testid='git-diff-toolbar-summary']",
    },
    cfg.selectors || {},
  );

  const events = [];
  const push = (event, data) => {
    const e = { t: epoch(), event, data };
    if (events.length < 2000) events.push(e);
  };

  const isVisible = (el) => {
    if (!el || !el.isConnected) return false;
    const r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) return false;
    if (
      r.bottom <= 0 ||
      r.right <= 0 ||
      r.top >= innerHeight ||
      r.left >= innerWidth
    )
      return false;
    const cs = getComputedStyle(el);
    if (
      cs.visibility === "hidden" ||
      cs.display === "none" ||
      Number(cs.opacity) === 0
    )
      return false;
    return document.visibilityState === "visible";
  };
  const firstVisible = (selector) => {
    for (const el of document.querySelectorAll(selector))
      if (isVisible(el)) return el;
    return null;
  };

  // ------------------------------------------------------------ landmarks (M1/M2)
  const lm = { dom: {}, visible: {}, painted: {}, ready: null };
  let lmWaiters = [];
  const lmCheck = () => {
    const now = epoch();
    let newlyVisible = false;
    for (const name of ["sidebarRow", "composer"]) {
      const sel = SEL[name];
      if (lm.dom[name] === undefined && document.querySelector(sel))
        lm.dom[name] = now;
      if (lm.visible[name] === undefined && firstVisible(sel)) {
        lm.visible[name] = now;
        newlyVisible = true;
      }
    }
    if (
      newlyVisible &&
      lm.visible.sidebarRow !== undefined &&
      lm.visible.composer !== undefined &&
      !lm.ready
    ) {
      lm.ready = {
        visibleAt: Math.max(lm.visible.sidebarRow, lm.visible.composer),
      };
      nextPaint().then((t) => {
        lm.ready.paintedAt = t;
        lm.painted.both = t;
        push("landmarks", { ...lm });
        for (const w of lmWaiters) w();
        lmWaiters = [];
      });
    }
  };
  // Check on every frame until ready (visibility can change without a mutation) and on mutations.
  const lmLoop = () => {
    if (lm.ready) return;
    lmCheck();
    nativeRaf(lmLoop);
  };
  const lmStart = () => {
    nativeRaf(lmLoop);
    try {
      new MutationObserver(() => {
        if (!lm.ready) lmCheck();
      }).observe(document.documentElement, { childList: true, subtree: true });
    } catch {}
  };
  if (document.documentElement) lmStart();
  else document.addEventListener("readystatechange", lmStart, { once: true });

  const waitLandmarks = (timeoutMs = 120000) =>
    new Promise((resolve) => {
      const done = () =>
        resolve({
          ok: !!(lm.ready && lm.ready.paintedAt),
          ...JSON.parse(JSON.stringify(lm)),
          visibility: document.visibilityState,
          hasFocus: document.hasFocus(),
          timeOrigin: performance.timeOrigin,
        });
      if (lm.ready && lm.ready.paintedAt) return done();
      lmWaiters.push(done);
      setTimeout(done, timeoutMs);
    });

  // ------------------------------------------------------------ composer echo
  // mode "exec": execCommand insertText inside the page.
  // mode "external": arm, then the driver injects text (CDP Input.insertText);
  // t0 = the beforeinput event's timestamp. Echo = t0 -> text in editor DOM -> painted.
  let armed = null;
  const composerEl = () =>
    firstVisible(SEL.composer) || document.querySelector(SEL.composer);
  const armEcho = (marker = "x") => {
    const editor = composerEl();
    if (!editor) return { ok: false, reason: "no composer" };
    editor.focus();
    const sel = getSelection();
    if (sel) {
      sel.selectAllChildren(editor);
      sel.collapseToEnd();
    }
    const before = (editor.textContent || "").length;
    let t0 = null;
    const onBefore = (e) => {
      if (t0 === null) t0 = performance.timeOrigin + e.timeStamp;
    };
    document.addEventListener("beforeinput", onBefore, true);
    document.addEventListener("keydown", onBefore, true);
    const p = new Promise((resolve) => {
      let finished = false;
      const finish = (ok, domAt) => {
        if (finished) return;
        finished = true;
        mo.disconnect();
        clearTimeout(timer);
        document.removeEventListener("beforeinput", onBefore, true);
        document.removeEventListener("keydown", onBefore, true);
        if (!ok) return resolve({ ok: false, reason: "timeout", t0 });
        nextPaint().then((paintedAt) =>
          resolve({
            ok: true,
            t0,
            domAt,
            paintedAt,
            domMs: round(domAt - t0),
            echoMs: round(paintedAt - t0),
            activeIsEditor: document.activeElement === editor,
          }),
        );
      };
      const check = () => {
        if ((editor.textContent || "").length > before) finish(true, epoch());
      };
      const mo = new MutationObserver(check);
      mo.observe(editor, {
        childList: true,
        subtree: true,
        characterData: true,
      });
      const timer = setTimeout(() => finish(false), 3000);
    });
    armed = { editor, p, marker };
    return { ok: true };
  };
  const echoResult = async () => {
    if (!armed) return { ok: false, reason: "not armed" };
    const r = await armed.p;
    const editor = armed.editor;
    armed = null;
    // remove the probe char again (no draft left behind)
    try {
      editor.focus();
      document.execCommand("delete", false);
      editor.blur();
    } catch {}
    return r;
  };
  const echoExec = async (marker = "x") => {
    const a = armEcho(marker);
    if (!a.ok) return a;
    const t0 = epoch();
    const inserted = document.execCommand("insertText", false, marker);
    const r = await echoResult();
    if (r.t0 === null || r.t0 === undefined) {
      r.t0 = t0;
      if (r.ok) {
        r.domMs = round(r.domAt - t0);
        r.echoMs = round(r.paintedAt - t0);
      }
    }
    r.execCommand = inserted;
    r.mode = "exec";
    return r;
  };

  // ------------------------------------------------------------ frame recorder
  const frameStats = (intervals) => {
    const a = intervals.slice().sort((p, q) => p - q);
    const q = (f) =>
      a.length
        ? a[Math.min(a.length - 1, Math.max(0, Math.ceil(f * a.length) - 1))]
        : null;
    const over = (ms) =>
      a.length
        ? round((100 * a.filter((x) => x > ms).length) / a.length)
        : null;
    return {
      frames: a.length,
      p50: round(q(0.5)),
      p95: round(q(0.95)),
      p99: round(q(0.99)),
      max: round(a[a.length - 1]),
      pctOver16_7: over(16.7),
      pctOver33: over(33.4),
      meanFps: a.length
        ? round(1000 / (a.reduce((s, x) => s + x, 0) / a.length))
        : null,
    };
  };
  let rec = null;
  const startFrames = () => {
    rec = { intervals: [], last: null, running: true, startedAt: epoch() };
    const tick = (ts) => {
      if (!rec || !rec.running) return;
      if (rec.last !== null) rec.intervals.push(ts - rec.last);
      rec.last = ts;
      nativeRaf(tick);
    };
    nativeRaf(tick);
    return { ok: true };
  };
  const stopFrames = () => {
    if (!rec) return { ok: false };
    rec.running = false;
    const r = {
      ok: true,
      ...frameStats(rec.intervals),
      durationMs: round(epoch() - rec.startedAt),
      intervals: rec.intervals.map((x) => round(x, 1)),
    };
    rec = null;
    return r;
  };

  // ------------------------------------------------------------ scroller helpers
  const scrollableAncestor = (el) => {
    for (let n = el && el.parentElement; n; n = n.parentElement) {
      const cs = getComputedStyle(n);
      if (
        /(auto|scroll)/.test(cs.overflowY) &&
        n.scrollHeight > n.clientHeight + 10
      )
        return n;
    }
    return document.scrollingElement;
  };
  const findScroller = (rowSelector, scrollerSelector) => {
    if (scrollerSelector) {
      const s = document.querySelector(scrollerSelector);
      if (s) return s;
    }
    const rows = [...document.querySelectorAll(rowSelector)].filter(isVisible);
    if (!rows.length) return null;
    return scrollableAncestor(rows[0]);
  };

  // Coverage of the scroller viewport by row elements (merged vertical intervals).
  // Rows are tracked with an IntersectionObserver (root = scroller), so only rows
  // near the viewport are measured each frame.
  const makeCoverage = (scroller, rowSelector) => {
    const live = new Set();
    const io = new IntersectionObserver(
      (entries) => {
        for (const e of entries) {
          if (e.isIntersecting) live.add(e.target);
          else live.delete(e.target);
        }
      },
      {
        root: scroller === document.scrollingElement ? null : scroller,
        threshold: [0],
      },
    );
    const observed = new WeakSet();
    const observeAll = () => {
      for (const el of scroller.querySelectorAll(rowSelector))
        if (!observed.has(el)) {
          observed.add(el);
          io.observe(el);
        }
    };
    observeAll();
    const mo = new MutationObserver(observeAll);
    mo.observe(scroller, { childList: true, subtree: true });
    const measure = () => {
      const vr =
        scroller === document.scrollingElement
          ? { top: 0, bottom: innerHeight }
          : scroller.getBoundingClientRect();
      const top = vr.top,
        bottom = vr.bottom,
        h = Math.max(1, bottom - top);
      const iv = [];
      for (const el of live) {
        if (!el.isConnected) {
          live.delete(el);
          continue;
        }
        const r = el.getBoundingClientRect();
        const a = Math.max(top, r.top),
          b = Math.min(bottom, r.bottom);
        if (b > a && r.width > 1) iv.push([a, b]);
      }
      iv.sort((p, q) => p[0] - q[0]);
      let covered = 0,
        cur = null;
      for (const [a, b] of iv) {
        if (!cur || a > cur[1]) {
          if (cur) covered += cur[1] - cur[0];
          cur = [a, b];
        } else cur[1] = Math.max(cur[1], b);
      }
      if (cur) covered += cur[1] - cur[0];
      return { uncovered: 1 - covered / h, rows: live.size };
    };
    return {
      measure,
      stop: () => {
        io.disconnect();
        mo.disconnect();
      },
    };
  };

  // ------------------------------------------------------------ settle (M5a / M7)
  // Settled = scroller geometry and first visible row unchanged for quietMs.
  const waitSettled = async ({
    rowSelector = SEL.timelineRow,
    scrollerSelector = null,
    quietMs = 500,
    timeoutMs = 60000,
    minRows = 1,
  } = {}) => {
    const t0 = epoch();
    let lastSig = null,
      lastChange = null,
      firstRowsAt = null;
    for (;;) {
      await tickOrTimeout();
      const now = epoch();
      if (now - t0 > timeoutMs)
        return { ok: false, reason: "timeout", firstRowsAt, lastChange };
      const rows = [...document.querySelectorAll(rowSelector)];
      if (rows.length < minRows) continue;
      const sc = findScroller(rowSelector, scrollerSelector);
      if (!sc) continue;
      if (firstRowsAt === null) firstRowsAt = now;
      const vis = rows.find(isVisible);
      const sig = [
        sc.scrollHeight,
        Math.round(sc.scrollTop),
        rows.length,
        vis
          ? vis.getAttribute("data-timeline-row-id") ||
            vis.getAttribute("data-index") ||
            ""
          : "",
        vis ? Math.round(vis.getBoundingClientRect().top) : 0,
      ].join("|");
      if (sig !== lastSig) {
        lastSig = sig;
        lastChange = now;
        continue;
      }
      if (now - lastChange >= quietMs) {
        const last = rows[rows.length - 1];
        const atBottom = sc.scrollHeight - sc.clientHeight - sc.scrollTop < 4;
        return {
          ok: true,
          firstRowsAt,
          settledAt: lastChange,
          confirmedAt: now,
          rows: rows.length,
          scrollHeight: sc.scrollHeight,
          atBottom,
          lastRowVisible: isVisible(last),
        };
      }
    }
  };

  // ------------------------------------------------------------ scroll driver (M5b / M7)
  // From the bottom (or top for direction "down"), scroll at pxPerSec for durationMs.
  // Each frame: first sample coverage (= what the previous frame painted), then move.
  const scrollRun = async ({
    rowSelector = SEL.timelineRow,
    scrollerSelector = null,
    pxPerSec = 3000,
    durationMs = 10000,
    direction = "up",
    blankThreshold = 0.25,
    startAt = "auto",
  } = {}) => {
    const sc = findScroller(rowSelector, scrollerSelector);
    if (!sc) return { ok: false, reason: "no scroller" };
    if (startAt === "bottom" || (startAt === "auto" && direction === "up"))
      sc.scrollTop = sc.scrollHeight;
    if (startAt === "top" || (startAt === "auto" && direction === "down"))
      sc.scrollTop = 0;
    await nextPaint();
    await nextPaint();
    const cov = makeCoverage(sc, rowSelector);
    // IntersectionObserver delivers asynchronously: let it report, then take the static
    // (not scrolling) uncovered fraction as the baseline (gaps/margins between rows).
    await nextPaint();
    await nextPaint();
    await nextPaint();
    const bs = [];
    for (let i = 0; i < 5; i++) {
      bs.push(cov.measure().uncovered);
      await new Promise((r) => nativeRaf(r));
    }
    bs.sort((p, q) => p - q);
    const base = { uncovered: bs[2] };
    const sign = direction === "up" ? -1 : 1;
    const intervals = [];
    let last = null,
      acc = 0,
      moved = 0,
      blankFrames = 0,
      maxUncovered = 0,
      edgeAt = null,
      ioEmpty = 0;
    const startTop = sc.scrollTop,
      t0 = epoch();
    const samples = [];
    await new Promise((resolve) => {
      const tick = (ts) => {
        const m = cov.measure();
        if (m.rows === 0) ioEmpty++;
        const excess = m.uncovered - Math.max(0, base.uncovered);
        if (last !== null) {
          intervals.push(ts - last);
          if (excess > blankThreshold) blankFrames++;
          maxUncovered = Math.max(maxUncovered, m.uncovered);
        }
        const dt = last === null ? 16.7 : ts - last;
        last = ts;
        acc += (pxPerSec * dt) / 1000;
        const step = Math.floor(acc);
        acc -= step;
        const before = sc.scrollTop;
        sc.scrollTop = before + sign * step;
        moved += Math.abs(sc.scrollTop - before);
        if (samples.length < 4000)
          samples.push([
            round(ts, 1),
            Math.round(sc.scrollTop),
            round(m.uncovered, 3),
          ]);
        const atEdge =
          direction === "up"
            ? sc.scrollTop <= 0
            : sc.scrollTop + sc.clientHeight >= sc.scrollHeight - 1;
        if (atEdge && edgeAt === null) edgeAt = epoch();
        // keep going at the edge for up to 1 s (a list that loads older rows may extend), then stop
        if (
          epoch() - t0 >= durationMs ||
          (edgeAt !== null && epoch() - edgeAt > 1000)
        )
          return resolve();
        nativeRaf(tick);
      };
      nativeRaf(tick);
    });
    cov.stop();
    const fs = frameStats(intervals);
    return {
      ok: true,
      ...fs,
      blankFrames,
      blankPct: fs.frames ? round((100 * blankFrames) / fs.frames) : null,
      ioEmptyFrames: ioEmpty,
      baseUncovered: round(base.uncovered, 3),
      maxUncovered: round(maxUncovered, 3),
      blankThreshold,
      pxMoved: Math.round(moved),
      achievedPxPerSec: round(moved / ((epoch() - t0) / 1000), 1),
      hitEdge: edgeAt !== null,
      edgeAfterMs: edgeAt === null ? null : round(edgeAt - t0),
      startTop: Math.round(startTop),
      scrollHeight: sc.scrollHeight,
      clientHeight: sc.clientHeight,
      intervals: intervals.map((x) => round(x, 1)),
      samples,
    };
  };

  // ------------------------------------------------------------ diff tab (M7)
  const visibleText = (el) =>
    (el.textContent || "").replace(/\s+/g, " ").trim();
  const clickEl = (el) => {
    el.dispatchEvent(
      new PointerEvent("pointerdown", {
        bubbles: true,
        cancelable: true,
        pointerType: "mouse",
        button: 0,
      }),
    );
    el.dispatchEvent(
      new MouseEvent("mousedown", {
        bubbles: true,
        cancelable: true,
        button: 0,
      }),
    );
    el.dispatchEvent(
      new PointerEvent("pointerup", {
        bubbles: true,
        cancelable: true,
        pointerType: "mouse",
        button: 0,
      }),
    );
    el.dispatchEvent(
      new MouseEvent("mouseup", { bubbles: true, cancelable: true, button: 0 }),
    );
    el.click();
  };
  const clickByText = (selector, text) => {
    const wanted = String(text).toLowerCase();
    const c = [...document.querySelectorAll(selector)];
    const el =
      c.find((x) => visibleText(x).toLowerCase() === wanted) ||
      c.find((x) => visibleText(x).toLowerCase().startsWith(wanted));
    if (!el) return { clicked: false, candidates: c.length };
    clickEl(el);
    return { clicked: true, text: visibleText(el).slice(0, 60) };
  };
  const openThread = (threadId) => {
    const el = document.querySelector(
      threadId
        ? `[data-sidebar-thread-id="${CSS.escape(threadId)}"]`
        : SEL.sidebarRow,
    );
    if (!el) return { clicked: false };
    const target = el.matches("a, button, [role='button']")
      ? el
      : el.querySelector("a, button, [role='button']") || el;
    const t = epoch();
    clickEl(target);
    return {
      clicked: true,
      at: t,
      id: el.getAttribute("data-sidebar-thread-id"),
    };
  };
  // Diff tab: in bb it lives in the right panel; open the panel first when needed.
  // Returns `at` = the click on the Diff tab (M7 origin).
  const tryOpenDiffTab = async () => {
    let tab = clickByText("[role='tab']", "Diff");
    if (tab.clicked) return { ...tab, at: epoch(), via: "tab" };
    const diffBtn = [
      ...document.querySelectorAll("button[aria-label], button[title]"),
    ].find((b) =>
      /show diff panel/i.test(
        b.getAttribute("aria-label") || b.getAttribute("title") || "",
      ),
    );
    if (diffBtn) {
      const at = epoch();
      clickEl(diffBtn);
      return { clicked: true, at, via: "show-diff-panel" };
    }
    const toggle = [
      ...document.querySelectorAll("button[aria-label], button[title]"),
    ].find((b) =>
      /show right panel/i.test(
        b.getAttribute("aria-label") || b.getAttribute("title") || "",
      ),
    );
    if (toggle) {
      clickEl(toggle);
      for (let i = 0; i < 100; i++) {
        await sleep(30);
        const b = [
          ...document.querySelectorAll("button[aria-label], button[title]"),
        ].find((x) =>
          /show diff panel/i.test(
            x.getAttribute("aria-label") || x.getAttribute("title") || "",
          ),
        );
        if (b) {
          const at = epoch();
          clickEl(b);
          return { clicked: true, at, via: "right-panel+show-diff-panel" };
        }
        if (
          [...document.querySelectorAll("[role='tab']")].some((x) =>
            visibleText(x).toLowerCase().startsWith("diff"),
          )
        )
          break;
      }
      tab = clickByText("[role='tab']", "Diff");
      if (tab.clicked) return { ...tab, at: epoch(), via: "panel+tab" };
    }
    const toggles = [
      ...document.querySelectorAll("button[aria-label], button[title]"),
    ].filter((b) =>
      /panel/i.test(
        b.getAttribute("aria-label") || b.getAttribute("title") || "",
      ),
    );
    return {
      clicked: false,
      tabs: [...document.querySelectorAll("[role='tab']")].map((e) =>
        visibleText(e).slice(0, 30),
      ),
      panelToggles: toggles
        .map((b) => b.getAttribute("aria-label") || b.getAttribute("title"))
        .slice(0, 8),
    };
  };
  const clickPanelToggle = (label) => {
    const b = [
      ...document.querySelectorAll("button[aria-label], button[title]"),
    ].find(
      (x) =>
        (x.getAttribute("aria-label") || x.getAttribute("title")) === label,
    );
    if (!b) return { clicked: false };
    clickEl(b);
    return { clicked: true };
  };
  // After the Diff tab was clicked at `since`: first card painted, list complete (summary count or stable list).
  const waitDiff = async ({
    since = epoch(),
    expectFiles = 0,
    timeoutMs = 120000,
    quietMs = 500,
  } = {}) => {
    let firstCardAt = null,
      firstCardPaintedAt = null,
      summaryAt = null,
      summaryText = null,
      files = null,
      capped = false;
    let lastSig = null,
      lastChange = epoch();
    const t0 = epoch();
    for (;;) {
      await tickOrTimeout();
      const now = epoch();
      if (firstCardAt === null) {
        const card = firstVisible(SEL.diffCard);
        if (card && visibleText(card).length > 0) {
          firstCardAt = now;
          firstCardPaintedAt = await nextPaint();
        }
      }
      const s = document.querySelector(SEL.diffSummary);
      if (s) {
        const txt = visibleText(s);
        // bb: "2,501 files · …" or, capped, "500+ files · shown +a -b"
        const m = /([\d,]+)(\+?)\s+(?:changed\s+)?files?/i.exec(txt);
        const n = m ? Number(m[1].replace(/,/g, "")) : null;
        if (txt !== summaryText) {
          summaryText = txt;
        }
        if (n !== null) {
          files = n;
          capped = m[2] === "+";
          if (
            summaryAt === null &&
            (!expectFiles || n >= expectFiles || capped)
          )
            summaryAt = now;
        }
      }
      if (firstCardAt === null && now - since > 2000) {
        // bb shows git failures in the panel with a Retry button (e.g. "git ... status ... timed out after 15000ms")
        const err = [...document.querySelectorAll("button")].find(
          (b) => visibleText(b) === "Retry",
        );
        if (err) {
          const box = err.parentElement && err.parentElement.parentElement;
          return {
            ok: false,
            reason:
              "diff error: " +
              (box ? visibleText(box).slice(0, 200) : "Retry shown"),
            since,
            files,
            summaryText,
          };
        }
      }
      const cards = document.querySelectorAll(SEL.diffCard).length;
      const holder =
        document.querySelector(SEL.diffCard) &&
        document.querySelector(SEL.diffCard).parentElement;
      const sig = `${cards}|${holder ? holder.style.height : ""}|${summaryText}`;
      if (sig !== lastSig) {
        lastSig = sig;
        lastChange = now;
      }
      const complete =
        firstCardAt !== null &&
        (summaryAt !== null || (!expectFiles && now - lastChange >= quietMs));
      if (complete && now - lastChange >= quietMs) {
        return {
          ok: true,
          since,
          firstCardAt,
          firstCardPaintedAt,
          firstCardMs: round(firstCardPaintedAt - since),
          listCompleteAt: summaryAt ?? lastChange,
          listCompleteMs: round((summaryAt ?? lastChange) - since),
          files,
          capped,
          summaryText,
          cardsInDom: cards,
        };
      }
      if (now - t0 > timeoutMs)
        return {
          ok: false,
          reason: "timeout",
          since,
          firstCardAt,
          firstCardMs: firstCardPaintedAt
            ? round(firstCardPaintedAt - since)
            : null,
          files,
          summaryText,
          cardsInDom: cards,
        };
    }
  };

  // ------------------------------------------------------------ stream stamps (M6a)
  // Deltas carry ⟦S<epoch ms>⟧ (bb scripted-echo `stamp` directive). Stamps are
  // monotonic per stream, so each mutation scans backwards from the end of the
  // changed text only until it meets a stamp it has already seen.
  let st = null;
  const STAMP_OPEN = "⟦S";
  const scanText = (text, now) => {
    let end = text.length;
    for (let guard = 0; guard < 5000; guard++) {
      const i = text.lastIndexOf(STAMP_OPEN, end - 1);
      if (i < 0) break;
      const j = text.indexOf("⟧", i);
      if (j > i) {
        const v = text.slice(i + 2, j);
        if (st.seen.has(v)) break;
        st.seen.set(v, now);
        st.pending.push(v);
      }
      end = i;
      if (end <= 0) break;
    }
  };
  const startStamps = () => {
    st = {
      seen: new Map(),
      painted: new Map(),
      pending: [],
      startedAt: epoch(),
      flushScheduled: false,
    };
    const flush = () => {
      st.flushScheduled = false;
      const batch = st.pending.splice(0);
      if (!batch.length) return;
      nextPaint().then((t) => {
        for (const v of batch) st.painted.set(v, t);
      });
    };
    st.mo = new MutationObserver((muts) => {
      const now = epoch();
      for (const m of muts) {
        if (m.type === "characterData") scanText(m.target.data || "", now);
        else
          for (const n of m.addedNodes)
            scanText(n.nodeType === 3 ? n.data : n.textContent || "", now);
      }
      if (st.pending.length && !st.flushScheduled) {
        st.flushScheduled = true;
        queueMicrotask(flush);
      }
    });
    st.mo.observe(document.body, {
      childList: true,
      subtree: true,
      characterData: true,
    });
    return { ok: true };
  };
  const stopStamps = async () => {
    if (!st) return { ok: false };
    st.mo.disconnect();
    await nextPaint();
    await nextPaint();
    const lat = [],
      domLat = [];
    for (const [v, domAt] of st.seen) {
      const stamp = Number(v.split(":").pop());
      if (!Number.isFinite(stamp)) continue;
      domLat.push(domAt - stamp);
      const p = st.painted.get(v);
      if (p !== undefined) lat.push(p - stamp);
    }
    const s = (xs) => {
      const a = xs.slice().sort((p, q) => p - q);
      const q = (f) =>
        a.length
          ? round(
              a[
                Math.min(a.length - 1, Math.max(0, Math.ceil(f * a.length) - 1))
              ],
            )
          : null;
      return {
        n: a.length,
        p50: q(0.5),
        p95: q(0.95),
        p99: q(0.99),
        max: q(1),
      };
    };
    const r = { ok: true, paint: s(lat), dom: s(domLat), stamps: st.seen.size };
    st = null;
    return r;
  };

  // ------------------------------------------------------------ resources (M11b)
  const resources = () => {
    const entries = performance.getEntriesByType("resource");
    const plugin = [];
    for (const e of entries)
      if (e.name.includes("/plugin-app-assets/"))
        plugin.push({
          name: e.name.replace(location.origin, ""),
          start: round(e.startTime),
          end: round(e.responseEnd),
          decodedBodySize: e.decodedBodySize || 0,
          transferSize: e.transferSize || 0,
        });
    const nav = performance.getEntriesByType("navigation")[0];
    return {
      timeOrigin: performance.timeOrigin,
      count: entries.length,
      pluginAssets: plugin,
      pluginCount: plugin.length,
      pluginLastEnd: plugin.length
        ? Math.max(...plugin.map((p) => p.end))
        : null,
      pluginBytes: plugin.reduce((s, p) => s + p.decodedBodySize, 0),
      dcl: nav ? round(nav.domContentLoadedEventEnd) : null,
      load: nav ? round(nav.loadEventEnd) : null,
      paint: performance
        .getEntriesByType("paint")
        .map((p) => ({ name: p.name, startTime: round(p.startTime) })),
    };
  };

  const info = () => ({
    url: location.href,
    visibility: document.visibilityState,
    hasFocus: document.hasFocus(),
    innerWidth,
    innerHeight,
    dpr: devicePixelRatio,
    ua: navigator.userAgent,
    timeOrigin: performance.timeOrigin,
    now: epoch(),
    sidebarRows: document.querySelectorAll(SEL.sidebarRow).length,
    timelineRows: document.querySelectorAll(SEL.timelineRow).length,
    diffCards: document.querySelectorAll(SEL.diffCard).length,
    tabs: [...document.querySelectorAll("[role='tab']")]
      .map((e) => visibleText(e).slice(0, 30))
      .slice(0, 20),
  });

  window.__mxW = Object.freeze({
    version: 1,
    epoch,
    sleep,
    nextPaint,
    info,
    events: () => events.slice(),
    waitLandmarks,
    landmarks: () => JSON.parse(JSON.stringify(lm)),
    armEcho,
    echoResult,
    echoExec,
    startFrames,
    stopFrames,
    waitSettled,
    scrollRun,
    findScrollerInfo: (rowSelector = SEL.timelineRow) => {
      const s = findScroller(rowSelector);
      return s
        ? {
            tag: s.tagName,
            cls: String(s.className).slice(0, 120),
            scrollHeight: s.scrollHeight,
            clientHeight: s.clientHeight,
          }
        : null;
    },
    openThread,
    tryOpenDiffTab,
    clickPanelToggle,
    clickByText,
    waitDiff,
    startStamps,
    stopStamps,
    resources,
  });
  push("installed", { url: location.href });
})();
