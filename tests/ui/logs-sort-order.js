// parity: macos windows linux
// Container and Compose logs sort order toggle: Oldest first (default) <-> Newest first,
// live incoming log chunks in newest-first mode, filtering, selection/copy, and restore.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));

kiri.on({
  type: "lists",
  containers: [
    { Id: "c1", Names: ["/api"], Image: "node:22", ImageID: "sha256:1", State: "running", Status: "Up 5m", Created: 1, Ports: [], Labels: {} },
    { Id: "d1", Names: ["/shop-web-1"], Image: "nginx:alpine", ImageID: "sha256:2", State: "running", Status: "Up 5m", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "shop", "com.docker.compose.service": "web" } },
  ],
  images: [], volumes: [], networks: [],
});
kiri.on({
  type: "composeprojects",
  logos: {},
  projects: [{
    name: "shop",
    dir: "/w/shop",
    files: ["/w/shop/compose.yaml"],
    readable: true,
    services: [{ name: "web", image: "nginx:alpine", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] }, { name: "db", image: "postgres:17", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] }],
    containers: [{ service: "web", id: "d1", name: "shop-web-1", image: "nginx:alpine", state: "running", status: "Up 5m" }],
  }],
});

// 1. Container Logs
show("containers");
openDetail("c1");
setTab("logs");
kiri.on({
  type: "logs",
  id: "c1",
  parts: [
    { e: false, t: "[INFO] line one\n[WARN] line two\n" },
    { e: true, t: "ERROR: line three\n" },
  ],
});

const ctrRows = () => [...document.querySelectorAll("#dbody .console.numbered > div")].map((d) => [d.dataset.n, d.textContent]);

t("Container Logs: defaults to Oldest first in chronological order", () => {
  const b = document.querySelector("[data-logsort]");
  if (!b) throw new Error("missing [data-logsort] button");
  eq(b.getAttribute("aria-pressed"), "false", "default aria-pressed");
  eq(b.textContent.trim(), "Oldest first ↑", "default label");
  eq(ctrRows(), [["1", "[INFO] line one"], ["2", "[WARN] line two"], ["3", "ERROR: line three"]], "chronological rows");
});

t("Container Logs: toggling to Newest first reverses rendered lines and pins scrollTop to 0", () => {
  const b = document.querySelector("[data-logsort]");
  click(b);
  eq(b.getAttribute("aria-pressed"), "true", "newest-first aria-pressed");
  eq(b.textContent.trim(), "Newest first ↓", "newest-first label");
  eq(ctrRows(), [["3", "ERROR: line three"], ["2", "[WARN] line two"], ["1", "[INFO] line one"]], "reversed rows");
  eq(document.querySelector("#dbody .console.numbered").scrollTop, 0, "scrollTop pinned at top");
});

t("Container Logs: live incoming multi-line chunks prepend at the top in newest-first order", () => {
  kiri.on({
    type: "logs",
    id: "c1",
    parts: [{ e: false, t: "[INFO] line four\n[WARN] line five\n" }],
  });
  eq(ctrRows(), [
    ["5", "[WARN] line five"],
    ["4", "[INFO] line four"],
    ["3", "ERROR: line three"],
    ["2", "[WARN] line two"],
    ["1", "[INFO] line one"],
  ], "live chunks prepended newest-first");
  eq(document.querySelector("#dbody .console.numbered").scrollTop, 0, "scrollTop remains 0");
});

t("Container Logs: search filter and selection/copy work in newest-first mode", () => {
  const filter = document.getElementById("log-filter");
  filter.value = "warn";
  filter.dispatchEvent(new Event("input", { bubbles: true }));
  const visible = [...document.querySelectorAll("#dbody .console.numbered > div")].filter((d) => !d.classList.contains("hide"));
  eq(visible.map((d) => d.textContent), ["[WARN] line five", "[WARN] line two"], "filtered newest-first");
  filter.value = "";
  filter.dispatchEvent(new Event("input", { bubbles: true }));

  const log = document.querySelector("#dbody .console.numbered");
  getSelection().selectAllChildren(log);
  eq(getSelection().toString().trim().split("\n"), [
    "[WARN] line five",
    "[INFO] line four",
    "ERROR: line three",
    "[WARN] line two",
    "[INFO] line one",
  ], "copied in newest-first display order without line numbers");
  getSelection().removeAllRanges();
});

t("Container Logs: toggling back to Oldest first restores chronological order", () => {
  const b = document.querySelector("[data-logsort]");
  click(b);
  eq(b.getAttribute("aria-pressed"), "false", "restored aria-pressed");
  eq(b.textContent.trim(), "Oldest first ↑", "restored label");
  eq(ctrRows(), [
    ["1", "[INFO] line one"],
    ["2", "[WARN] line two"],
    ["3", "ERROR: line three"],
    ["4", "[INFO] line four"],
    ["5", "[WARN] line five"],
  ], "chronological order restored");
});

R.push("ITEM container log sort button: " + document.querySelector("[data-logsort]").textContent.trim());

// 2. Compose Project Logs
show("compose");
cmpOpen("shop");
click(document.querySelector('[data-cmptab="logs"]'));
kiri.on({
  type: "composelogs",
  name: "shop",
  lines: [
    { svc: "db", t: "2026-11-30T10:00:01.000Z", text: "database ready" },
    { svc: "web", t: "2026-11-30T10:00:02.000Z", text: "listening on 80" },
    { svc: "web", t: "2026-11-30T10:00:03.000Z", text: "GET / 200" },
  ],
});

const cmpRows = () => [...document.querySelectorAll(".cmp-logs > div")].map((d) => d.textContent);
const cmpPills = () => [...document.querySelectorAll("[data-cmplogsvc]")].map((b) => b.dataset.cmplogsvc);

t("Compose Logs: one service at a time; defaults to Oldest first", () => {
  eq(cmpPills(), ["web", "db"], "service pills");
  eq(cmp.logSvc, "web", "defaults to first service from the file");
  const b = document.querySelector("[data-cmplogsort]");
  if (!b) throw new Error("missing [data-cmplogsort] button");
  eq(b.getAttribute("aria-pressed"), "false", "default aria-pressed");
  eq(b.textContent.trim(), "Oldest first ↑", "default label");
  eq(cmpRows(), [
    "10:00:02 listening on 80",
    "10:00:03 GET / 200",
  ], "chronological web logs only");
  eq(!!document.querySelector("#cmplog-filter"), true, "find field");
  eq(!!document.querySelector("[data-cmplogcopy]"), true, "copy");
  eq(!!document.querySelector("[data-cmplogclear]"), true, "clear");
  eq(!!document.querySelector("[data-cmplogopen]"), false, "no open log file on Compose");
});

t("Compose Logs: toggling to Newest first reverses the active service's lines; new snapshot updates that service", () => {
  click(document.querySelector("[data-cmplogsort]"));
  const b = document.querySelector("[data-cmplogsort]");
  eq(b.getAttribute("aria-pressed"), "true", "newest-first aria-pressed");
  eq(b.textContent.trim(), "Newest first ↓", "newest-first label");
  eq(cmpRows(), [
    "10:00:03 GET / 200",
    "10:00:02 listening on 80",
  ], "reversed web logs");

  kiri.on({
    type: "composelogs",
    name: "shop",
    lines: [
      { svc: "db", t: "2026-11-30T10:00:01.000Z", text: "database ready" },
      { svc: "web", t: "2026-11-30T10:00:02.000Z", text: "listening on 80" },
      { svc: "web", t: "2026-11-30T10:00:03.000Z", text: "GET / 200" },
      { svc: "web", t: "2026-11-30T10:00:04.000Z", text: "POST /ok" },
      { svc: "db", t: "2026-11-30T10:00:05.000Z", text: "checkpoint complete" },
    ],
  });
  eq(cmpRows()[0], "10:00:04 POST /ok", "new web line appears at top");
});

t("Compose Logs: switching service and restoring Oldest first", () => {
  click(document.querySelector('[data-cmplogsvc="db"]'));
  eq(cmp.logSvc, "db", "switched to db");
  click(document.querySelector("[data-cmplogsort]"));
  const b = document.querySelector("[data-cmplogsort]");
  eq(b.getAttribute("aria-pressed"), "false", "restored aria-pressed");
  eq(cmpRows(), [
    "10:00:01 database ready",
    "10:00:05 checkpoint complete",
  ], "chronological db logs");
});

R.push("ITEM compose log sort button: " + document.querySelector("[data-cmplogsort]").textContent.trim());
report(R);
