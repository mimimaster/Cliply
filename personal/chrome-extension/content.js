(() => {
  const MAX_BYTES = 20 * 1024 * 1024;
  let lastMedia = null;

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
      x >= rect.left - 2 &&
      x <= rect.right + 2 &&
      y >= rect.top - 2 &&
      y <= rect.bottom + 2
    );
  }

  function findMediaAtPoint(target, x, y) {
    const stack = document.elementsFromPoint ? document.elementsFromPoint(x, y) : [];

    // 1. Direct <video> in hit stack (pierces X/Twitter transparent overlay divs).
    for (const el of stack) {
      if (el.tagName === "VIDEO") {
        const url = extractVideoUrl(el);
        if (url) {
          return { url, kind: "video", poster: resolveUrl(el.poster || "") };
        }
      }
    }

    // 2. Sibling/descendant <video> inside nearby ancestor container covering (x, y).
    let cur = target;
    for (let depth = 0; depth < 8 && cur && cur !== document.body; depth++) {
      if (cur.querySelectorAll) {
        const videos = cur.querySelectorAll("video");
        for (const v of videos) {
          if (pointInRect(v.getBoundingClientRect(), x, y)) {
            const url = extractVideoUrl(v);
            if (url) {
              return { url, kind: "video", poster: resolveUrl(v.poster || "") };
            }
          }
        }
      }
      cur = cur.parentElement;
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

    // 4. Sibling/descendant <img> under overlay covering (x, y).
    cur = target;
    for (let depth = 0; depth < 6 && cur && cur !== document.body; depth++) {
      if (cur.querySelectorAll) {
        const imgs = cur.querySelectorAll("img");
        for (const img of imgs) {
          if (pointInRect(img.getBoundingClientRect(), x, y)) {
            const url = extractImageUrl(img);
            if (url) {
              return { url, kind: "image" };
            }
          }
        }
      }
      cur = cur.parentElement;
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

  document.addEventListener(
    "contextmenu",
    (e) => {
      const hit = findMediaAtPoint(e.target, e.clientX, e.clientY);
      lastMedia = hit ? { ...hit, ts: Date.now() } : null;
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
              error: "该视频是分段流媒体（MSE），暂不支持直接抓取；普通 GIF 动图和图片可直接右键保存",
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
