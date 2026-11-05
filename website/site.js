(() => {
  "use strict";
  const root = document.documentElement;
  const repo = (window.GLEE_SITE && window.GLEE_SITE.repo || "").trim();
  const github = repo ? `https://github.com/${repo}` : "";

  // Links that point at the project's GitHub pages.
  const targets = {
    source: github,
    releases: github && `${github}/releases`,
    "privacy-policy": github && `${github}/blob/main/PRIVACY.md`,
  };
  document.querySelectorAll("[data-link]").forEach((a) => {
    const href = targets[a.dataset.link];
    if (href) {
      a.href = href;
      a.rel = "noopener";
    } else {
      a.hidden = true;
    }
  });

  // Download buttons go to the latest release once a repository is configured.
  const ua = navigator.userAgent || "";
  const os = /Mac/i.test(ua) && !/iPhone|iPad/i.test(ua) ? "mac" : /Windows/i.test(ua) ? "windows" : "";
  const latest = github && `${github}/releases/latest`;
  document.querySelectorAll("[data-download]").forEach((a) => {
    if (latest) {
      a.href = latest;
      a.rel = "noopener";
    }
    if (a.dataset.primary !== undefined && os) {
      a.textContent = os === "mac" ? "Download for macOS" : "Download for Windows";
    }
  });
  const note = document.querySelector("[data-os-note]");
  if (note && os) {
    note.textContent = os === "mac"
      ? "macOS 14 or newer, Apple Silicon or Intel. Windows version also available."
      : "Windows 10 and 11. macOS version also available.";
  }
  const downloadNote = document.querySelector("[data-download-note]");
  if (downloadNote && !latest) {
    downloadNote.textContent = "Downloads will be linked here when the first release is published.";
  }

  // Header border once the page scrolls.
  const header = document.querySelector(".site-header");
  const onScroll = () => header && header.classList.toggle("scrolled", window.scrollY > 8);
  onScroll();
  window.addEventListener("scroll", onScroll, { passive: true });

  // Gentle reveal on scroll. Content stays visible without JavaScript.
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const items = document.querySelectorAll(".reveal");
  if (!reduced && "IntersectionObserver" in window) {
    root.classList.add("js");
    const io = new IntersectionObserver((entries) => {
      entries.forEach((entry) => {
        if (entry.isIntersecting) {
          entry.target.classList.add("in");
          io.unobserve(entry.target);
        }
      });
    }, { rootMargin: "0px 0px -8% 0px", threshold: 0.08 });
    items.forEach((el) => io.observe(el));
  }
})();
