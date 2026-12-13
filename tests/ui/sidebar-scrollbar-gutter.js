// parity: macos windows linux
// Sidebar uses a custom 6px thumb (native overlay bars fatten on hover past
// the selection pills). Native scrollbar is hidden; the lane stays 6px + 2px.
const R = [];
const t = (name, fn) => { try { fn(); R.push("PASS " + name); } catch (e) { R.push("FAIL " + name + ": " + e.message); } };
const eq = (a, b, m) => { if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(m + ": got " + JSON.stringify(a) + " want " + JSON.stringify(b)); };

t("side-nav hides native scrollbar and draws a fixed 6px thumb lane", () => {
  const nav = document.querySelector(".side-nav");
  const body = document.querySelector(".side-nav-body");
  const bar = document.querySelector(".side-nav-bar");
  const thumb = document.querySelector(".side-nav-thumb");
  eq(!!nav && !!body && !!bar && !!thumb, true, "custom scroll pieces present");
  eq(typeof syncSideNavScroll, "function", "syncSideNavScroll available");
  const w = getComputedStyle(nav).getPropertyValue("--nav-scroll-w").trim();
  const gap = getComputedStyle(nav).getPropertyValue("--nav-scroll-gap").trim();
  eq([w, gap], ["6px", "2px"], "scroll lane vars");
  eq(getComputedStyle(body).scrollbarWidth, "none", "native scrollbar-width none");
  // Reveal the lane to measure — width stays 6px even when "hovered" via .drag.
  const wasHidden = bar.hidden;
  bar.hidden = false;
  eq(getComputedStyle(bar).width, "6px", "custom bar width fixed at 6px");
  eq(getComputedStyle(bar).marginInlineStart, "2px", "2px gap before thumb");
  thumb.classList.add("drag");
  eq(getComputedStyle(bar).width, "6px", "bar stays 6px while thumb active/hover");
  thumb.classList.remove("drag");
  bar.hidden = wasHidden;
  syncSideNavScroll();
});

t("main content sits ~5px past the sidebar", () => {
  const aside = document.querySelector("aside");
  const main = document.querySelector("main");
  const content = $("content");
  eq(getComputedStyle(aside).paddingInlineEnd, "2px", "aside right pad tight");
  eq(getComputedStyle(document.documentElement).getPropertyValue("--main-inline-start").trim(), "5px", "main inset var");
  eq(getComputedStyle(content).paddingInlineStart, "5px", "content left pad");
  const gap = Math.round(content.getBoundingClientRect().left - aside.getBoundingClientRect().right);
  eq(gap >= 0 && gap <= 2, true, "sidebar/main abut (border only), gap=" + gap);
  void main;
});

R.push("ITEM side-nav custom 6px thumb");
R.push("ITEM main-inline-start 5px");
report(R);
