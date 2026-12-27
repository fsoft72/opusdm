/** Behaviour of the OpusDM website: tabs, lightbox, copy button and entry animation. */
"use strict";

/** Show the panel that belongs to the selected tab and hide the others. */
function selectTab(tabs, chosen) {
  for (const tab of tabs) {
    const on = tab === chosen;
    tab.setAttribute("aria-selected", String(on));
    tab.tabIndex = on ? 0 : -1;
    document.getElementById(tab.getAttribute("aria-controls")).hidden = !on;
  }
}

/** Wire click and arrow keys on every tab group. */
function initTabs() {
  for (const group of document.querySelectorAll("[data-tabs]")) {
    const tabs = [...group.querySelectorAll('[role="tab"]')];
    selectTab(tabs, tabs[0]);
    tabs.forEach((tab, i) => {
      tab.addEventListener("click", () => selectTab(tabs, tab));
      tab.addEventListener("keydown", (e) => {
        const step = { ArrowRight: 1, ArrowLeft: -1 }[e.key];
        if (!step) return;
        const next = tabs[(i + step + tabs.length) % tabs.length];
        selectTab(tabs, next);
        next.focus();
      });
    });
  }
}

/** Open a screenshot at full size in a dialog. */
function initLightbox() {
  const box = document.getElementById("lightbox");
  const big = box.querySelector("img");
  for (const button of document.querySelectorAll(".zoom")) {
    button.addEventListener("click", () => {
      const img = button.querySelector("img");
      big.src = img.src;
      big.alt = img.alt;
      box.showModal();
    });
  }
  box.addEventListener("click", () => box.close());
}

/** Copy the install commands to the clipboard and say whether it worked. */
function initCopy() {
  for (const button of document.querySelectorAll("[data-copy]")) {
    button.addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(document.querySelector(button.dataset.copy).textContent);
        button.textContent = "Copied";
      } catch (error) {
        console.error("copy failed:", error);
        button.textContent = "Select and copy";
      }
      setTimeout(() => { button.textContent = "Copy"; }, 2000);
    });
  }
}

/** Fade elements in when they reach the viewport. */
function initReveal() {
  if (!("IntersectionObserver" in window)) return;
  document.documentElement.classList.add("js");
  const seen = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      entry.target.classList.add("in");
      seen.unobserve(entry.target);
    }
  }, { rootMargin: "0px 0px -8% 0px" });
  document.querySelectorAll(".reveal").forEach((el) => seen.observe(el));
}

initTabs();
initLightbox();
initCopy();
initReveal();
