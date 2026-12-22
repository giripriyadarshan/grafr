(function () {
  "use strict";

  const scriptEl =
    document.currentScript || document.querySelector("script[data-grafr-version]");
  if (!scriptEl) {
    return;
  }

  const currentVersionId = scriptEl.getAttribute("data-grafr-version") || "";
  const rawBase = scriptEl.getAttribute("data-grafr-base") || "/";
  const baseUrl = rawBase.endsWith("/") ? rawBase : rawBase + "/";

  function normalizePrefix(url) {
    if (!url) {
      return "";
    }
    return url.endsWith("/") ? url : url + "/";
  }

  function findActivePrefix(entry, pathname) {
    const candidates = [entry.url].concat(Array.isArray(entry.aliases) ? entry.aliases : []);
    for (const candidate of candidates) {
      const prefix = normalizePrefix(candidate);
      if (prefix && pathname.startsWith(prefix)) {
        return prefix;
      }
    }
    return normalizePrefix(entry.url);
  }

  function renderSwitcher(entries, currentEntry) {
    const container = document.querySelector("#mdbook-menu-bar .right-buttons");
    if (!container || document.getElementById("grafr-version-switcher")) {
      return;
    }

    const wrapper = document.createElement("div");
    wrapper.id = "grafr-version-switcher";

    const select = document.createElement("select");
    select.id = "grafr-version-select";
    select.setAttribute("aria-label", "Documentation version");

    for (const entry of entries) {
      const option = document.createElement("option");
      option.value = normalizePrefix(entry.url);
      option.textContent = entry.label || entry.id;
      if (currentEntry && entry.id === currentEntry.id) {
        option.selected = true;
      }
      select.appendChild(option);
    }

    select.addEventListener("change", async function () {
      const targetUrl = normalizePrefix(select.value);
      if (!targetUrl) {
        return;
      }

      const pathname = window.location.pathname;
      let relPath = "";
      if (currentEntry) {
        const prefix = findActivePrefix(currentEntry, pathname);
        if (prefix && pathname.startsWith(prefix)) {
          relPath = pathname.slice(prefix.length);
        }
      }

      const hash = window.location.hash || "";
      if (!relPath) {
        window.location.assign(targetUrl + hash);
        return;
      }

      const candidateUrl = targetUrl + relPath;
      try {
        const response = await fetch(candidateUrl, { method: "HEAD", cache: "no-cache" });
        if (response.ok) {
          window.location.assign(candidateUrl + hash);
          return;
        }
      } catch (_err) {
        // Fall back to target version root if HEAD check fails.
      }
      window.location.assign(targetUrl);
    });

    wrapper.appendChild(select);
    container.prepend(wrapper);
  }

  function renderBanner(currentEntry, latestEntry) {
    if (!currentEntry || currentEntry.status === "latest") {
      return;
    }
    const main = document.querySelector("#mdbook-content main");
    if (!main || main.querySelector(".grafr-version-banner")) {
      return;
    }

    const banner = document.createElement("div");
    banner.setAttribute("role", "note");
    banner.className = "grafr-version-banner";

    const latestUrl = latestEntry ? normalizePrefix(latestEntry.url) : baseUrl + "latest/";
    const latestLabel = latestEntry ? latestEntry.label || latestEntry.id : "latest stable";

    if (currentEntry.status === "dev") {
      banner.classList.add("grafr-version-banner--dev");
      banner.textContent =
        "You are viewing unreleased development documentation from main. ";
      if (latestEntry) {
        const link = document.createElement("a");
        link.href = latestUrl;
        link.textContent = "Switch to " + latestLabel;
        banner.appendChild(link);
        banner.appendChild(document.createTextNode("."));
      }
    } else if (currentEntry.status === "eol") {
      banner.classList.add("grafr-version-banner--eol");
      banner.textContent =
        "This documentation (" +
        (currentEntry.label || currentEntry.id) +
        ") is for an end-of-life release line and no longer receives updates. ";
      const link = document.createElement("a");
      link.href = latestUrl;
      link.textContent = "View latest stable docs (" + latestLabel + ")";
      banner.appendChild(link);
      banner.appendChild(document.createTextNode("."));
    } else if (currentEntry.status === "maintained") {
      banner.classList.add("grafr-version-banner--maintained");
      banner.textContent =
        "You are viewing documentation for an older maintained release line (" +
        (currentEntry.label || currentEntry.id) +
        "). ";
      const link = document.createElement("a");
      link.href = latestUrl;
      link.textContent = "View latest stable docs (" + latestLabel + ")";
      banner.appendChild(link);
      banner.appendChild(document.createTextNode("."));
    } else {
      return;
    }

    main.prepend(banner);
  }

  async function init() {
    let manifest;
    try {
      const response = await fetch(baseUrl + "versions.json", { cache: "no-cache" });
      if (!response.ok) {
        return;
      }
      manifest = await response.json();
    } catch (_err) {
      // Fail silently when opened directly from local disk or without versions.json.
      return;
    }

    if (!manifest || !Array.isArray(manifest.versions) || manifest.versions.length === 0) {
      return;
    }

    const pathname = window.location.pathname;
    const currentEntry =
      manifest.versions.find(function (entry) {
        return entry.id === currentVersionId;
      }) ||
      manifest.versions.find(function (entry) {
        const aliases = Array.isArray(entry.aliases) ? entry.aliases : [];
        return aliases.some(function (alias) {
          return pathname.startsWith(normalizePrefix(alias));
        });
      }) ||
      null;

    const latestEntry =
      manifest.versions.find(function (entry) {
        return entry.status === "latest";
      }) || null;

    renderSwitcher(manifest.versions, currentEntry);
    renderBanner(currentEntry, latestEntry);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
