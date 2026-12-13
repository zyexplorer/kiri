// parity: macos windows linux
// Compose Logs toolbar: Find, level, wrap, follow, copy, clear — must actually change the view.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };
const click = (el) => el.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }));
const lines = () => [...document.querySelectorAll("#cmplog > div")].map((d) => d.dataset.raw || d.textContent);

ui.vm = "running";
kiri.on({ type: "lists", containers: [
  { Id: "n1", Names: ["/szda-nacos-1"], Image: "nacos", State: "running", Status: "Up", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "szda", "com.docker.compose.service": "nacos" } },
  { Id: "r1", Names: ["/szda-redis-1"], Image: "redis", State: "running", Status: "Up", Created: 1, Ports: [], Labels: { "com.docker.compose.project": "szda", "com.docker.compose.service": "redis" } },
], images: [], volumes: [], networks: [] });
kiri.on({ type: "composeprojects", logos: {}, projects: [{
  name: "szda", dir: "/w/szda", files: ["/w/szda/compose.yaml"], readable: true, updated: 1,
  services: [{ name: "nacos", image: "nacos", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] },
    { name: "redis", image: "redis", build: "", ports: [], volumes: [], depends: [], networks: ["default"], kinds: [] }],
  containers: [
    { service: "nacos", id: "n1", name: "szda-nacos-1", image: "nacos", state: "running", status: "Up" },
    { service: "redis", id: "r1", name: "szda-redis-1", image: "redis", state: "running", status: "Up" },
  ],
}] });
show("compose");
cmpOpen("szda");
click(document.querySelector('[data-cmptab="logs"]'));
kiri.on({ type: "composelogs", name: "szda", lines: [
  { svc: "nacos", t: "2026-03-12T15:32:01Z", text: "INFO Tomcat started on port 8848" },
  { svc: "nacos", t: "2026-03-12T15:32:02Z", text: "WARN Ignoring binders" },
  { svc: "nacos", t: "2026-03-12T15:32:03Z", text: "ERROR something broke" },
  { svc: "redis", t: "2026-03-12T15:32:04Z", text: "Ready to accept connections" },
] });

t("Find filters lines without losing the field", () => {
  const input = $("cmplog-filter");
  eq(!!input, true, "find field");
  input.focus();
  input.value = "WARN";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  eq(document.activeElement === input, true, "focus kept");
  eq(lines().some((x) => /WARN/i.test(x)) && lines().every((x) => /WARN/i.test(x)), true, "only warn");
  eq($("cmplog-count").textContent.includes("1"), true, "count");
  input.value = "";
  input.dispatchEvent(new Event("input", { bubbles: true }));
  eq(lines().length, 3, "nacos lines restored");
});

t("Level filter keeps Error rows", () => {
  const sel = $("cmplog-level");
  sel.value = "error";
  sel.dispatchEvent(new Event("change", { bubbles: true }));
  eq(lines().map((x) => x.includes("ERROR")), [true], "error only");
  sel.value = "";
  sel.dispatchEvent(new Event("change", { bubbles: true }));
  eq(lines().length, 3, "all levels back");
});

t("Wrap toggles nowrap on the console", () => {
  const box = $("cmplog-wrap");
  eq(box.checked, true, "wrap on by default");
  box.checked = false;
  box.dispatchEvent(new Event("change", { bubbles: true }));
  eq($("cmplog").classList.contains("nowrap"), true, "nowrap class");
  box.checked = true;
  box.dispatchEvent(new Event("change", { bubbles: true }));
  eq($("cmplog").classList.contains("nowrap"), false, "wrap restored");
});

t("Copy sends visible lines", () => {
  sent.length = 0;
  click(document.querySelector("[data-cmplogcopy]"));
  const copy = sent.find((x) => x.type === "term" && x.name === "copy");
  eq(!!copy && /Tomcat started/.test(copy.value) && /ERROR something broke/.test(copy.value), true, "copied");
});

t("Clear sticks across Follow refresh; Refresh brings lines back", () => {
  click(document.querySelector("[data-cmplogclear]"));
  eq(lines().length, 0, "cleared");
  eq($("cmplog").textContent.includes("No matches") || $("cmplog").textContent.includes("No logs"), true, "empty state");
  // Follow / poll must not undo Clear with the same old snapshot.
  kiri.on({ type: "composelogs", name: "szda", lines: [
    { svc: "nacos", t: "2026-03-12T15:32:01Z", text: "INFO Tomcat started on port 8848" },
    { svc: "nacos", t: "2026-03-12T15:32:02Z", text: "WARN Ignoring binders" },
    { svc: "nacos", t: "2026-03-12T15:32:03Z", text: "ERROR something broke" },
  ] });
  eq(lines().length, 0, "still cleared after follow snapshot");
  // A newer line after the watermark still shows (like container Clear).
  kiri.on({ type: "composelogs", name: "szda", lines: [
    { svc: "nacos", t: "2026-03-12T15:32:01Z", text: "INFO Tomcat started on port 8848" },
    { svc: "nacos", t: "2026-03-12T15:32:03Z", text: "ERROR something broke" },
    { svc: "nacos", t: "2026-03-12T15:33:00Z", text: "INFO fresh after clear" },
  ] });
  eq(lines(), ["15:33:00 INFO fresh after clear"], "only newer than watermark");
  sent.length = 0;
  click(document.querySelector("[data-cmplogs]"));
  eq(sent.some((m) => m.type === "composelogs"), true, "refresh asks again");
  kiri.on({ type: "composelogs", name: "szda", lines: [
    { svc: "nacos", t: "2026-03-12T15:32:01Z", text: "INFO back again" },
  ] });
  eq(lines().some((x) => /back again/.test(x)), true, "lines after refresh");
});

t("Follow asks for a fresh snapshot", () => {
  const box = $("cmplog-follow");
  box.checked = true;
  sent.length = 0;
  box.dispatchEvent(new Event("change", { bubbles: true }));
  eq(sent.some((m) => m.type === "composelogs" && m.name === "szda"), true, "follow refresh");
});

t("Compose Logs has no Open log file (path is inside the engine, not useful here)", () => {
  eq(!!document.querySelector("[data-cmplogopen]"), false, "no open-log button");
});

R.push("ITEM compose log toolbar find");
R.push("ITEM compose log toolbar level");
R.push("ITEM compose log toolbar clear sticks");
report(R);
