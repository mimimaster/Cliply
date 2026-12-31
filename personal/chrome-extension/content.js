(() => {
  const MAX_BYTES = 20 * 1024 * 1024;
  let lastMedia = null;
  let toastTimer = null;

  const HOST = (window.location && window.location.hostname || "").toLowerCase();
  const IS_X_SITE =
    HOST === "x.com" ||
    HOST.endsWith(".x.com") ||
    HOST === "twitter.com" ||
    HOST.endsWith(".twitter.com");
  const OVERLAY_HOSTS = [
    "x.com",
    "twitter.com",
    "reddit.com",
    "discord.com",
    "tenor.com",
    "giphy.com",
    "weibo.com",
    "xiaohongshu.com",
    "web.telegram.org",
    "bsky.app",
    "threads.net",
    "threads.com",
    "instagram.com",
  ];
  const IS_OVERLAY_SITE = OVERLAY_HOSTS.some((h) => HOST === h || HOST.endsWith("." + h));

  function showToast(text, isError = false) {
    try {
      const root = document.body || document.documentElement;
      if (!root) return;
      let el = document.getElementById("__cliply_sticker_toast__");
      if (!el) {
        el = document.createElement("div");
        el.id = "__cliply_sticker_toast__";
        Object.assign(el.style, {
          position: "fixed",
          top: "18px",
          right: "18px",
          zIndex: "2147483647",
          padding: "10px 14px",
          borderRadius: "10px",
          fontSize: "13px",
          fontWeight: "500",
          lineHeight: "1.4",
          fontFamily: "-apple-system, BlinkMacSystemFont, 'SF Pro Text', sans-serif",
          color: "#fff",
          boxShadow: "0 8px 24px rgba(0, 0, 0, 0.28)",
          pointerEvents: "none",
          transition: "opacity 0.2s ease",
          maxWidth: "340px",
          wordBreak: "break-word",
        });
        root.appendChild(el);
      }
      el.style.background = isError
        ? "rgba(185, 28, 28, 0.94)"
        : "rgba(24, 24, 27, 0.92)";
      el.textContent = text;
      el.style.opacity = "1";
      if (toastTimer) clearTimeout(toastTimer);
      toastTimer = setTimeout(() => {
        if (el) el.style.opacity = "0";
      }, isError ? 4200 : 2600);
    } catch (_) {
      // ignore toast errors on restricted pages
    }
  }

  function resolveUrl(raw) {
    if (!raw || typeof raw !== "string") {
      return "";
    }
    const trimmed = raw.trim();
    if (!trimmed) {
      return "";
    }
    try {
      return new URL(trimmed, document.baseURI).href;
    } catch (_) {
      return trimmed;
    }
  }

  function extractVideoUrl(video) {
    if (!video || video.tagName !== "VIDEO") {
      return "";
    }
    const candidates = [];
    const directSrc = resolveUrl(video.getAttribute("src"));
    if (directSrc) candidates.push(directSrc);
    const sources = video.querySelectorAll("source[src]");
    for (const s of sources) {
      const u = resolveUrl(s.getAttribute("src"));
      if (u) candidates.push(u);
    }
    const current = resolveUrl(video.currentSrc);
    if (current) candidates.push(current);

    // Prefer direct http(s) MP4 over blob: when both exist.
    const httpCandidate = candidates.find(
      (u) => u.startsWith("http://") || u.startsWith("https://")
    );
    return httpCandidate || candidates[0] || "";
  }

  function extractImageUrl(img) {
    if (!img || img.tagName !== "IMG") {
      return "";
    }
    return resolveUrl(img.currentSrc || img.getAttribute("src") || img.src || "");
  }

  function extractBgImageUrl(el) {
    if (!el || el.nodeType !== Node.ELEMENT_NODE) {
      return "";
    }
    const bg = window.getComputedStyle(el).backgroundImage;
    if (!bg || bg === "none") {
      return "";
    }
    const match = bg.match(/url\((['"]?)(.*?)\1\)/i);
    if (!match || !match[2]) {
      return "";
    }
    const url = resolveUrl(match[2]);
    if (url.startsWith("http://") || url.startsWith("https://") || url.startsWith("data:")) {
      return url;
    }
    return "";
  }

  function pointInRect(rect, x, y) {
    return (
      rect &&
      rect.width >= 20 &&
      rect.height >= 20 &&
      x >= rect.left - 4 &&
      x <= rect.right + 4 &&
      y >= rect.top - 4 &&
      y <= rect.bottom + 4
    );
  }

  function findMediaAtPoint(target, x, y) {
    const stack = document.elementsFromPoint ? document.elementsFromPoint(x, y) : [];

    // 1. Direct <video> in hit stack (pierces transparent overlay divs).
    for (const el of stack) {
      if (el.tagName === "VIDEO") {
        const url = extractVideoUrl(el);
        if (url) {
          return { url, kind: "video", poster: resolveUrl(el.poster || "") };
        }
      }
    }

    // 2. Hit-test ALL <video> elements in document (immune to deep React wrapper nesting on X).
    const allVideos = document.querySelectorAll("video");
    for (const v of allVideos) {
      if (pointInRect(v.getBoundingClientRect(), x, y)) {
        const url = extractVideoUrl(v);
        if (url) {
          return { url, kind: "video", poster: resolveUrl(v.poster || "") };
        }
      }
    }

    // 3. Direct <img> in hit stack.
    for (const el of stack) {
      if (el.tagName === "IMG") {
        const url = extractImageUrl(el);
        if (url) {
          return { url, kind: "image" };
        }
      }
    }

    // 4. Deep fallback scan for overlay-wrapped <img> elements only on sites known to place
    // transparent hit layers over media (avoids O(N) layout thrashing on arbitrary huge pages).
    if (IS_OVERLAY_SITE) {
      const allImgs = document.querySelectorAll("img");
      let bestImg = null;
      let bestArea = Infinity;
      for (const img of allImgs) {
        const rect = img.getBoundingClientRect();
        if (pointInRect(rect, x, y)) {
          const url = extractImageUrl(img);
          if (url) {
            const area = rect.width * rect.height;
            if (area < bestArea) {
              bestArea = area;
              bestImg = url;
            }
          }
        }
      }
      if (bestImg) {
        return { url: bestImg, kind: "image" };
      }
    }

    // 5. CSS background-image fallback.
    for (const el of stack) {
      const url = extractBgImageUrl(el);
      if (url) {
        return { url, kind: "image" };
      }
    }

    return null;
  }

  // Register on `window` in capture phase at document_start so we run BEFORE X/Twitter's React
  // contextmenu hijack that calls preventDefault() and hides Chrome's native context menu.
  window.addEventListener(
    "contextmenu",
    (e) => {
      const hit = findMediaAtPoint(e.target, e.clientX, e.clientY);
      lastMedia = hit ? { ...hit, ts: Date.now() } : null;
      if (IS_X_SITE && hit) {
        e.stopImmediatePropagation();
      }
    },
    true
  );

  function arrayBufferToBase64(buffer) {
    const bytes = new Uint8Array(buffer);
    const chunkSize = 0x8000;
    let binary = "";
    for (let i = 0; i < bytes.length; i += chunkSize) {
      const slice = bytes.subarray(i, i + chunkSize);
      binary += String.fromCharCode.apply(null, slice);
    }
    return btoa(binary);
  }

  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (!msg || typeof msg !== "object") {
      return false;
    }
    if (msg.type === "cliply_toast") {
      showToast(msg.text || "", Boolean(msg.isError));
      sendResponse({ ok: true });
      return false;
    }
    if (msg.type === "cliply_get_last_media") {
      if (lastMedia && Date.now() - lastMedia.ts <= 20000) {
        sendResponse({ ok: true, media: lastMedia });
      } else {
        sendResponse({ ok: true, media: null });
      }
      return false;
    }
    if (msg.type === "cliply_fetch_in_page") {
      (async () => {
        try {
          const resp = await fetch(msg.url, { credentials: "include" });
          if (!resp.ok) {
            throw new Error(`下载失败（HTTP ${resp.status}）`);
          }
          const buf = await resp.arrayBuffer();
          if (!buf || buf.byteLength === 0) {
            throw new Error("媒体内容为空");
          }
          if (buf.byteLength > MAX_BYTES) {
            throw new Error("媒体超过 20 MB 上限");
          }
          sendResponse({ ok: true, data_b64: arrayBufferToBase64(buf) });
        } catch (err) {
          const message = String(err && err.message ? err.message : err);
          if (typeof msg.url === "string" && msg.url.startsWith("blob:")) {
            sendResponse({
              ok: false,
              error: "该视频是分段流媒体（MSE），暂不支持直接抓取；普通推特 GIF 和图片可直接右键保存",
            });
          } else {
            sendResponse({ ok: false, error: message });
          }
        }
      })();
      return true;
    }
    return false;
  });
})();
