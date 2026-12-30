const MENU_ID = "cliply-add-sticker";
const NATIVE_HOST = "app.cliply.sticker_host";

chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: MENU_ID,
      title: "添加到 Cliply 表情包",
      contexts: ["image"],
    });
  });
});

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
    if (!srcUrl || srcUrl.startsWith("data:")) {
      return "";
    }
    const url = new URL(srcUrl);
    const seg = decodeURIComponent(url.pathname.split("/").pop() || "");
    const stem = seg.replace(/\.[a-zA-Z0-9]{1,5}$/, "").trim();
    if (!stem || /^[0-9a-f_-]{24,}$/i.test(stem)) {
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

async function fetchImageBase64(srcUrl) {
  if (srcUrl.startsWith("data:")) {
    const comma = srcUrl.indexOf(",");
    if (comma < 0) {
      throw new Error("无效的 data URL 图片");
    }
    const header = srcUrl.slice(0, comma);
    const payload = srcUrl.slice(comma + 1);
    if (header.includes(";base64")) {
      return payload;
    }
    const decoded = decodeURIComponent(payload);
    return btoa(decoded);
  }

  const resp = await fetch(srcUrl, { credentials: "include" });
  if (!resp.ok) {
    throw new Error(`下载图片失败（HTTP ${resp.status}）`);
  }
  const buf = await resp.arrayBuffer();
  if (!buf || buf.byteLength === 0) {
    throw new Error("图片内容为空");
  }
  if (buf.byteLength > 20 * 1024 * 1024) {
    throw new Error("图片超过 20 MB 上限");
  }
  return arrayBufferToBase64(buf);
}

chrome.contextMenus.onClicked.addListener(async (info) => {
  if (info.menuItemId !== MENU_ID || !info.srcUrl) {
    return;
  }
  try {
    const dataB64 = await fetchImageBase64(info.srcUrl);
    const label = guessLabelFromUrl(info.srcUrl);
    chrome.runtime.sendNativeMessage(
      NATIVE_HOST,
      {
        action: "add_sticker",
        data_b64: dataB64,
        label,
      },
      (resp) => {
        if (chrome.runtime.lastError) {
          notify(
            "Cliply 表情包连接失败",
            chrome.runtime.lastError.message || "请先运行本地安装脚本注册 Native Host"
          );
          return;
        }
        if (!resp || !resp.ok) {
          notify("添加表情失败", (resp && resp.error) || "未知错误");
          return;
        }
        const fmt = resp.format === "gif" ? "GIF 动图" : "PNG 图片";
        if (resp.status === "added") {
          notify("已加入 Cliply 表情包", `收藏成功（${fmt}），按 ⌘⇧E 随时呼出贴图`);
        } else {
          notify("已在 Cliply 表情包中", `这张${fmt}之前已经收藏过啦`);
        }
      }
    );
  } catch (err) {
    notify("收藏图片失败", String(err && err.message ? err.message : err));
  }
});
