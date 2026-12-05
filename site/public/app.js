// Illustrative agent activity for the hero board. Each pane plays its own
// script on a loop, out of step with the others, to show parallel work.

const SCRIPTS = [
  [
    { k: "text", s: "Looking at how sessions are created." },
    { k: "tool", s: "Read src/auth/session.ts" },
    { k: "tool", s: "Read src/routes/login.ts" },
    { k: "text", s: "The callback route is missing. Adding it." },
    { k: "tool", s: "Edit src/routes/callback.ts", add: 42 },
    { k: "tool", s: "Edit src/auth/session.ts", add: 9, del: 3 },
    { k: "tool", s: "Run npm test -- auth" },
    { k: "ok", s: "18 passed" },
    { k: "done", s: "Callback route added and tested." },
  ],
  [
    { k: "text", s: "Finding tests that read the real clock." },
    { k: "tool", s: "Grep \"new Date()\" in tests/" },
    { k: "text", s: "invoice.test.ts depends on today's date." },
    { k: "tool", s: "Edit tests/invoice.test.ts", add: 6, del: 2 },
    { k: "tool", s: "Run vitest invoice --repeat 20" },
    { k: "ok", s: "20 runs, 0 failures" },
    { k: "done", s: "Test pinned to a fixed date." },
  ],
  [
    { k: "tool", s: "Edit package.json", add: 3, del: 3 },
    { k: "tool", s: "Run npm install" },
    { k: "tool", s: "Run npm run build" },
    { k: "text", s: "2 type errors in vite.config.ts." },
    { k: "tool", s: "Edit vite.config.ts", add: 5, del: 7 },
    { k: "tool", s: "Run npm run build" },
    { k: "ok", s: "Built in 2.1s" },
    { k: "done", s: "Upgraded. Build is clean." },
  ],
  [
    { k: "tool", s: "Read src/settings/Theme.tsx" },
    { k: "text", s: "Adding a theme picker to settings." },
    { k: "tool", s: "Edit src/settings/Theme.tsx", add: 31, del: 4 },
    { k: "tool", s: "Edit src/styles/tokens.css", add: 18 },
    { k: "ask", s: "Allow: npx playwright test settings?" },
    { k: "tool", s: "Run npx playwright test settings" },
    { k: "ok", s: "6 passed" },
    { k: "done", s: "Dark mode setting works." },
  ],
];

const STATE_TEXT = { working: "Working", approval: "Needs approval", done: "Done" };
const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function lineEl(step) {
  const li = document.createElement("li");
  if (step.k === "tool") li.className = "tool";
  if (step.k === "ok") li.className = "ok";
  if (step.k === "ask") li.className = "ask";
  return li;
}

function setStatus(pane, status) {
  pane.dataset.status = status;
  pane.querySelector("[data-state]").textContent = STATE_TEXT[status];
}

function setCounts(pane, add, del) {
  pane.querySelector("[data-add]").textContent = `+${add}`;
  pane.querySelector("[data-del]").textContent = `−${del}`;
}

function textFor(step) {
  return step.k === "ok" ? `✓ ${step.s}` : step.s;
}

function renderStatic(pane, script) {
  const log = pane.querySelector("[data-log]");
  let add = 0, del = 0;
  for (const step of script) {
    const li = lineEl(step);
    li.textContent = textFor(step);
    log.append(li);
    add += step.add || 0;
    del += step.del || 0;
  }
  setCounts(pane, add, del);
  setStatus(pane, "done");
}

async function play(pane, script, offset) {
  const log = pane.querySelector("[data-log]");
  await sleep(offset);
  for (;;) {
    log.replaceChildren();
    let add = 0, del = 0;
    setCounts(pane, 0, 0);
    setStatus(pane, "working");
    for (const step of script) {
      const li = lineEl(step);
      li.classList.add("cursor");
      log.append(li);
      while (log.children.length > 12) log.firstElementChild.remove();
      const text = textFor(step);
      for (let i = 1; i <= text.length; i++) {
        li.textContent = text.slice(0, i);
        await sleep(step.k === "text" || step.k === "done" ? 22 : 14);
      }
      li.classList.remove("cursor");
      if (step.k === "ask") {
        setStatus(pane, "approval");
        await sleep(3200);
        setStatus(pane, "working");
      }
      if (step.add || step.del) {
        add += step.add || 0;
        del += step.del || 0;
        setCounts(pane, add, del);
      }
      if (step.k === "done") setStatus(pane, "done");
      await sleep(step.k === "tool" ? 650 + Math.random() * 700 : 420);
    }
    await sleep(4200);
  }
}

document.querySelectorAll("[data-pane]").forEach((pane, i) => {
  const script = SCRIPTS[i];
  if (reduceMotion) renderStatic(pane, script);
  else play(pane, script, [0, 900, 1700, 400][i]);
});
