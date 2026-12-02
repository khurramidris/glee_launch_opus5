(() => {
  const supportedThemes = new Set(["glee", "sunshine", "white", "black", "purple"]);
  let theme = "glee";
  try {
    const savedTheme = localStorage.getItem("glee.ui.theme");
    if (savedTheme && supportedThemes.has(savedTheme)) {
      theme = savedTheme;
    }
  } catch {
    // Keep the default theme when WebView storage is unavailable.
  }
  document.documentElement.dataset.theme = theme;
  const isMac =
    (navigator.userAgentData && navigator.userAgentData.platform === "macOS") ||
    /Macintosh|Mac OS X/i.test(navigator.userAgent);
  if (isMac) {
    document.documentElement.dataset.platform = "macos";
  }
  document.documentElement.style.colorScheme = theme === "black" ? "dark" : "light";
})();
