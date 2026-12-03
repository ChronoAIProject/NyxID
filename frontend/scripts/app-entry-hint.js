// Parser-blocking, CSP-compatible entry choice. No credentials or API requests.
(() => {
  if (!["/", "/zh", "/zh/"].includes(location.pathname)) return;
  try {
    const name = location.protocol === "https:" ? "__Host-nyx_app_hint" : "nyxid_app_hint";
    if (!document.cookie.split(/;\s*/).includes(name + "=1")) return;
    // Navigation can wait on the app document. Never paint the old public body.
    document.documentElement.style.visibility = "hidden";
    location.replace("/assistant" + location.search + location.hash);
  } catch {
    document.documentElement.style.visibility = "";
  }
})();
