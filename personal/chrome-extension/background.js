const MENU_MEDIA_ID = "cliply-add-sticker-media";
const MENU_OVERLAY_ID = "cliply-add-sticker-overlay";
const NATIVE_HOST = "app.cliply.sticker_host";
const MAX_BYTES = 20 * 1024 * 1024;

// Sites that render GIFs/images under transparent overlay divs (e.g. X/Twitter <video> GIFs).
const OVERLAY_SITE_PATTERNS = [
  "*://x.com/*",
  "*://*.x.com/*",
  "*://twitter.com/*",
  "*://*.twitter.com/*",
  "*://reddit.com/*",
  "*://*.reddit.com/*",
  "*://discord.com/*",
  "*://*.discord.com/*",
  "*://tenor.com/*",
  "*://*.tenor.com/*",
  "*://giphy.com/*",
  "*://*.giphy.com/*",
  "*://weibo.com/*",
  "*://*.weibo.com/*",
  "*://xiaohongshu.com/*",
  "*://*.xiaohongshu.com/*",
  "*://web.telegram.org/*",
  "*://bsky.app/*",
  "*://www.threads.net/*",
  "*://www.threads.com/*",
  "*://www.instagram.com/*",
];

function registerContextMenus() {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: MENU_MEDIA_ID,
      title: "添加到 Cliply 表情包",
      contexts: ["image", "video"],
    });
    chrome.contextMenus.create({
      id: MENU_OVERLAY_ID,
      title: "添加到 Cliply 表情包",
      contexts: ["page"],
      documentUrlPatterns: OVERLAY_SITE_PATTERNS,
    });
  });
}

chrome.runtime.onInstalled.addListener(registerContextMenus);
chrome.runtime.onStartup.addListener(registerContextMenus);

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

function guessLabelFromUrl(srcUrl) {
  try {
    if (!srcUrl || srcUrl.startsWith("data:") || srcUrl.startsWith("blob:")) {
      return "";
    }
    const url = new URL(srcUrl);
    const seg = decodeURIComponent(url.pathname.split("/").pop() || "");
    const stem = seg.replace(/\.[a-zA-Z0-9]{1,5}$/, "").trim();
    if (!stem || /^[0-9a-zA-Z_-]{16,}$/i.test(stem)) {
      return "";
    }
    return stem.slice(0, 48);
  } catch (_) {
    return "";
  }
}

function notify(title, message) {
  chrome.notifications.create({
    type: "basic",
    iconUrl: "icon.png",
    title,
    message,
  });
}

function sendTabMessage(tabId, frameId, payload) {
  return new Promise((resolve) => {
    if (typeof tabId !== "number" || tabId < 0) {
      resolve({ ok: false, unreachable: true });
      return;
    }
    const opts = typeof frameId === "number" && frameId >= 0 ? { frameId } : undefined;
    chrome.tabs.sendMessage(tabId, payload, opts, (resp) => {
      if (chrome.runtime.lastError || !resp) {
        resolve({ ok: false, unreachable: true });
        return;
      }
      resolve(resp);
    });
  });
}

function feedback(tabId, frameId, title, message, isError = false) {
  sendTabMessage(tabId, frameId, {
    type: "cliply_toast",
    text: `${title}：${message}`,
    isError,
  });
  notify(title, message);
}

async function fetchUrlAsBase64Direct(url, withCredentials) {
  const resp = await fetch(url, {
    credentials: withCredentials ? "include" : "omit",
  });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status}`);
  }
  const buf = await resp.arrayBuffer();
  if (!buf || buf.byteLength === 0) {
    throw new Error("媒体内容为空");
  }
  if (buf.byteLength > MAX_BYTES) {
    throw new Error("媒体超过 20 MB 上限");
  }
  return arrayBufferToBase64(buf);
}

async function fetchMediaBase64(url, tabId, frameId) {
  if (url.startsWith("data:")) {
    const comma = url.indexOf(",");
    if (comma < 0) {
      throw new Error("无效的 data URL 媒体");
    }
    const header = url.slice(0, comma);
    const payload = url.slice(comma + 1);
    if (header.includes(";base64")) {
      return payload;
    }
    return btoa(decodeURIComponent(payload));
  }

  if (url.startsWith("blob:")) {
    const resp = await sendTabMessage(tabId, frameId, {
      type: "cliply_fetch_in_page",
      url,
    });
    if (!resp.ok || !resp.data_b64) {
      throw new Error(resp.error || "无法读取页面内 Blob 媒体（请刷新页面后再试）");
    }
    return resp.data_b64;
  }

  try {
    return await fetchUrlAsBase64Direct(url, true);
  } catch (credErr) {
    try {
      return await fetchUrlAsBase64Direct(url, false);
    } catch (_) {
      // Fallback to in-page fetch for sites with strict Referer/Origin anti-hotlinking.
      const pageResp = await sendTabMessage(tabId, frameId, {
        type: "cliply_fetch_in_page",
        url,
      });
      if (pageResp.ok && pageResp.data_b64) {
        return pageResp.data_b64;
      }
      throw new Error(
        `下载媒体失败（${String(credErr && credErr.message ? credErr.message : credErr)}）`
      );
    }
  }
}

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== MENU_MEDIA_ID && info.menuItemId !== MENU_OVERLAY_ID) {
    return;
  }
  const tabId = tab && typeof tab.id === "number" ? tab.id : -1;
  const frameId = typeof info.frameId === "number" ? info.frameId : 0;

  try {
    const probe = await sendTabMessage(tabId, frameId, { type: "cliply_get_last_media" });
    const probedMedia = probe && probe.ok ? probe.media : null;

    let targetUrl = "";
    let isVideo = false;
    if (probedMedia && probedMedia.kind === "video" && probedMedia.url) {
      // Prefer underlying animated <video> over static poster image.
      targetUrl = probedMedia.url;
      isVideo = true;
    } else if (info.srcUrl) {
      targetUrl = info.srcUrl;
      isVideo = info.mediaType === "video" || /\.mp4(\?|$)/i.test(targetUrl);
    } else if (probedMedia && probedMedia.url) {
      targetUrl = probedMedia.url;
      isVideo = probedMedia.kind === "video";
    }

    if (!targetUrl) {
      if (probe && probe.unreachable) {
        feedback(
          tabId,
          frameId,
          "请先刷新当前网页",
          "扩展刚更新，刷新此页面后即可直接右键收藏 GIF 动图",
          true
        );
      } else {
        feedback(tabId, frameId, "未检测到图片或 GIF", "请在图片或 GIF 动图上右键点击", true);
      }
      return;
    }

    if (isVideo) {
      sendTabMessage(tabId, frameId, {
        type: "cliply_toast",
        text: "正在下载并转为 GIF 动图…",
        isError: false,
      });
    }

    const dataB64 = await fetchMediaBase64(targetUrl, tabId, frameId);
    const label = guessLabelFromUrl(targetUrl);

    chrome.runtime.sendNativeMessage(
      NATIVE_HOST,
      {
        action: "add_sticker",
        data_b64: dataB64,
        label,
      },
      (resp) => {
        if (chrome.runtime.lastError) {
          feedback(
            tabId,
            frameId,
            "Cliply 表情包连接失败",
            chrome.runtime.lastError.message || "请先运行本地安装脚本注册 Native Host",
            true
          );
          return;
        }
        if (!resp || !resp.ok) {
          feedback(tabId, frameId, "添加表情失败", (resp && resp.error) || "未知错误", true);
          return;
        }
        const fmt = resp.format === "gif" ? "GIF 动图" : "PNG 图片";
        const suffix = isVideo ? "（已自动转为真 GIF）" : "";
        if (resp.status === "added") {
          feedback(
            tabId,
            frameId,
            "已加入 Cliply 表情包",
            `收藏成功（${fmt}）${suffix}，按 ⌘⇧E 随时呼出贴图`,
            false
          );
        } else {
          feedback(tabId, frameId, "已在 Cliply 表情包中", `这张${fmt}之前已经收藏过啦`, false);
        }
      }
    );
  } catch (err) {
    feedback(
      tabId,
      frameId,
      "收藏表情失败",
      String(err && err.message ? err.message : err),
      true
    );
  }
});
