(function () {
  "use strict";

  const SAFE_PREFIX_RE = /^\/(?:[A-Za-z0-9._~-]+\/)*$/;
  const SAFE_REL_RE = /^[A-Za-z0-9._~/-]+$/;
  const SAFE_HASH_RE = /^#[A-Za-z0-9._~:@!$&'()*+,;=%/-]*$/;

  const scriptEl =
    document.currentScript || document.querySelector("script[data-grafr-version]");
  if (!scriptEl) {
    return;
  }

  const currentVersionId = scriptEl.getAttribute("data-grafr-version") || "";
  const rawBase = scriptEl.getAttribute("data-grafr-base") || "/";

  function safeVersionPrefix(raw) {
    if (typeof raw !== "string" || !raw) {
      return null;
    }
    const normalized = raw.endsWith("/") ? raw : raw + "/";
    if (normalized.includes("..") || !SAFE_PREFIX_RE.test(normalized)) {
      return null;
    }
    return normalized;
  }

  function safeSameOriginUrl(prefix, relPath, hash) {
    const validPrefix = safeVersionPrefix(prefix);
    if (!validPrefix) {
      return null;
    }

    let validRel = "";
    if (typeof relPath === "string" && relPath) {
      const stripped = relPath.replace(/^\/+/, "");
      if (stripped && !stripped.includes("..") && SAFE_REL_RE.test(stripped)) {
        validRel = stripped;
      }
    }

    let validHash = "";
    if (typeof hash === "string" && hash && SAFE_HASH_RE.test(hash)) {
      validHash = hash;
    }

    try {
      const parsed = new URL(validPrefix + validRel + validHash, window.location.origin);
      if (
        parsed.origin !== window.location.origin ||
        (parsed.protocol !== "https:" && parsed.protocol !== "http:")
      ) {
        return null;
      }
      return parsed.pathname + parsed.hash;
    } catch (_err) {
      return null;
    }
  }

  function findActivePrefix(entry, pathname) {
    const candidates = [entry.url].concat(Array.isArray(entry.aliases) ? entry.aliases : []);
    for (const candidate of candidates) {
      const prefix = safeVersionPrefix(candidate);
      if (prefix && pathname.startsWith(prefix)) {
        return prefix;
      }
    }
    return safeVersionPrefix(entry.url);
  }

  function renderSwitcher(entries, currentEntry) {
    const container = document.querySelector("#mdbook-menu-bar .right-buttons");
    if (!container || document.getElementById("grafr-version-switcher")) {
      return;
    }

    const validEntries = entries.filter(function (entry) {
      return Boolean(entry && safeVersionPrefix(entry.url));
    });
    if (validEntries.length === 0) {
      return;
    }

    const wrapper = document.createElement("div");
    wrapper.id = "grafr-version-switcher";

    const select = document.createElement("select");
    select.id = "grafr-version-select";
    select.setAttribute("aria-label", "Documentation version");

    validEntries.forEach(function (entry, idx) {
      const option = document.createElement("option");
      option.value = String(idx);
      option.textContent = entry.label || entry.id;
      if (currentEntry && entry.id === currentEntry.id) {
        option.selected = true;
      }
      select.appendChild(option);
    });

    select.addEventListener("change", async function () {
      const chosen = validEntries[select.selectedIndex];
      if (!chosen) {
        return;
      }

      const targetPrefix = safeVersionPrefix(chosen.url);
      if (!targetPrefix) {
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
      const rootWithHash = safeSameOriginUrl(targetPrefix, "", hash);
      if (!relPath) {
        if (rootWithHash) {
          window.location.assign(rootWithHash);
        }
        return;
      }

      const candidatePath = safeSameOriginUrl(targetPrefix, relPath, "");
      const candidateWithHash = safeSameOriginUrl(targetPrefix, relPath, hash);
      if (candidatePath && candidateWithHash) {
        try {
          const response = await fetch(candidatePath, { method: "HEAD", cache: "no-cache" });
          if (response.ok) {
            window.location.assign(candidateWithHash);
            return;
          }
        } catch (_err) {
          // Fall back to target version root if HEAD check fails.
        }
      }

      const rootOnly = safeSameOriginUrl(targetPrefix, "", "");
      if (rootOnly) {
        window.location.assign(rootOnly);
      }
    });

    wrapper.appendChild(select);
    container.prepend(wrapper);
  }

  function renderBanner(currentEntry, latestEntry, manifestLatestUrl) {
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

    const latestUrl =
      (latestEntry && safeVersionPrefix(latestEntry.url)) ||
      safeVersionPrefix(manifestLatestUrl) ||
      "/latest/";
    const latestLabel = latestEntry ? latestEntry.label || latestEntry.id : "latest stable";

    function appendLatestLink(text) {
      const link = document.createElement("a");
      link.href = latestUrl;
      link.textContent = text;
      banner.appendChild(link);
      banner.appendChild(document.createTextNode("."));
    }

    if (currentEntry.status === "dev") {
      banner.classList.add("grafr-version-banner--dev");
      banner.textContent =
        "You are viewing unreleased development documentation from main. ";
      if (latestEntry) {
        appendLatestLink("Switch to " + latestLabel);
      }
    } else if (currentEntry.status === "eol") {
      banner.classList.add("grafr-version-banner--eol");
      banner.textContent =
        "This documentation (" +
        (currentEntry.label || currentEntry.id) +
        ") is for an end-of-life release line and no longer receives updates. ";
      appendLatestLink("View latest stable docs (" + latestLabel + ")");
    } else if (currentEntry.status === "maintained") {
      banner.classList.add("grafr-version-banner--maintained");
      banner.textContent =
        "You are viewing documentation for an older maintained release line (" +
        (currentEntry.label || currentEntry.id) +
        "). ";
      appendLatestLink("View latest stable docs (" + latestLabel + ")");
    } else {
      return;
    }

    main.prepend(banner);
  }

  async function init() {
    const baseUrl = safeVersionPrefix(rawBase) || "/";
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
          const prefix = safeVersionPrefix(alias);
          return Boolean(prefix && pathname.startsWith(prefix));
        });
      }) ||
      null;

    const latestEntry =
      manifest.versions.find(function (entry) {
        return entry.status === "latest";
      }) || null;

    renderSwitcher(manifest.versions, currentEntry);
    renderBanner(currentEntry, latestEntry, manifest.latest_url);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
