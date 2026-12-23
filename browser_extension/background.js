/*
 * IterLit Web Clipper — Background Service Worker (Manifest V3)
 *
 * Syncs queued offline clips (`litreader_pending_clips` in chrome.storage.local)
 * automatically as soon as the local IterLit app or background tray server is running.
 */

const DEFAULT_SERVER = 'http://127.0.0.1:8000';
const QUEUE_KEY = 'litreader_pending_clips';
const TAB_HISTORY_KEY = 'litreader_tab_history';
const ARTICLE_CACHE_KEY = 'litreader_recent_articles_v1';
const BATCH_STATE_KEY = 'litreader_batch_state_v1';
const ALARM_NAME = 'litreader_sync_queue';

const NON_ACADEMIC_HOSTS_BG = [
  'mail.google.com',
  'calendar.google.com',
  'drive.google.com',
  'docs.google.com',
  'sheets.google.com',
  'slides.google.com',
  'meet.google.com',
  'youtube.com',
  'youtu.be',
  'reddit.com',
  'twitter.com',
  'x.com',
  'facebook.com',
  'instagram.com',
  'linkedin.com',
  'slack.com',
  'teams.microsoft.com',
  'discord.com',
  'web.whatsapp.com',
  'notion.so',
  'chatgpt.com',
  'chat.openai.com',
  'claude.ai',
  'netflix.com',
  'spotify.com',
  'amazon.',
  'outlook.live.com',
  'outlook.office.com',
];

function isNonAcademicUrlBg(url, serverUrl = DEFAULT_SERVER) {
  if (!url || !/^https?:\/\//i.test(url)) return true;
  if (isLikelyPdfUrl(url)) return false;
  try {
    const u = new URL(url);
    const srv = new URL(serverUrl);
    if (u.origin === srv.origin) return true;
    const h = u.hostname.toLowerCase();
    if (h === 'localhost' || h === '127.0.0.1') return true;
    if (NON_ACADEMIC_HOSTS_BG.some((bad) => h === bad || h.endsWith(`.${bad}`) || h.includes(bad))) {
      return true;
    }
    if ((h.includes('google.') || h.includes('bing.com') || h.includes('duckduckgo.com')) && u.pathname.startsWith('/search')) {
      return true;
    }
    return false;
  } catch {
    return true;
  }
}

const tabStatusCache = new Map(); // url -> { status, title, ts }
const TAB_STATUS_CACHE_TTL_MS = 45 * 1000;

async function setTabLibraryBadge(tabId, status, paperTitle = '') {
  if (!tabId) return;
  try {
    if (status === 'downloaded') {
      await chrome.action.setBadgeText({ tabId, text: '✓' });
      await chrome.action.setBadgeBackgroundColor({ tabId, color: '#059669' });
      if (chrome.action.setBadgeTextColor) {
        await chrome.action.setBadgeTextColor({ tabId, color: '#ffffff' });
      }
      await chrome.action.setTitle({
        tabId,
        title: paperTitle
          ? `IterLit: Already downloaded ("${paperTitle.slice(0, 70)}")`
          : 'IterLit: Already downloaded in your Library',
      });
    } else if (status === 'needs_pdf') {
      await chrome.action.setBadgeText({ tabId, text: '↓' });
      await chrome.action.setBadgeBackgroundColor({ tabId, color: '#d97706' });
      if (chrome.action.setBadgeTextColor) {
        await chrome.action.setBadgeTextColor({ tabId, color: '#ffffff' });
      }
      await chrome.action.setTitle({
        tabId,
        title: paperTitle
          ? `IterLit: In Library (needs PDF) — click to attach ("${paperTitle.slice(0, 70)}")`
          : 'IterLit: In your Library without a PDF — click to attach',
      });
    } else {
      await chrome.action.setBadgeText({ tabId, text: '' });
      await chrome.action.setTitle({ tabId, title: 'Save to IterLit' });
    }
  } catch {
    // Tab may have been closed
  }
}

function quickProbePageForStatus() {
  const getMeta = (names) => {
    for (const n of names) {
      const el =
        document.querySelector(`meta[name="${n}" i]`) ||
        document.querySelector(`meta[property="${n}" i]`);
      if (el && el.content && el.content.trim()) return el.content.trim();
    }
    return '';
  };
  const pageUrl = window.location.href;
  const isPdf =
    document.contentType === 'application/pdf' ||
    /\.pdf(?:[?#].*)?$/i.test(pageUrl) ||
    Boolean(document.querySelector('embed[type="application/pdf"]'));
  const rawDoi =
    getMeta(['citation_doi', 'dc.identifier', 'prism.doi', 'bepress_citation_doi']) ||
    (pageUrl.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i) || [''])[0];
  const dm = (rawDoi || '').match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
  const doi = dm
    ? dm[0]
        .replace(/(?:\.full)?\.pdf$/i, '')
        .replace(/[.,;)\]]+$/, '')
    : '';
  let title = getMeta(['citation_title', 'dc.title']);
  if (!title && !isPdf && doi) {
    const h1 = document.querySelector('h1');
    title = (h1?.textContent || '').replace(/\s+/g, ' ').trim();
  }
  const hasAcademicMeta = Boolean(
    doi ||
      title ||
      getMeta(['citation_pdf_url', 'citation_journal_title', 'citation_author'])
  );
  return { isPdf, doi, title, hasAcademicMeta };
}

async function lookupCachedMetaForUrlBg(url) {
  try {
    const store = getSessionStore();
    const data = await store.get([ARTICLE_CACHE_KEY]);
    const list = Array.isArray(data[ARTICLE_CACHE_KEY]) ? data[ARTICLE_CACHE_KEY] : [];
    const lowUrl = String(url || '').toLowerCase();
    const piiM = lowUrl.match(/(s[0-9]{15,17}[0-9x]?)/i);
    const pii = piiM ? piiM[1].toUpperCase() : '';
    const urlBase = lowUrl.split('#')[0].split('?')[0].replace(/\/+$/, '');
    for (const item of list) {
      if (!item) continue;
      const mKey = String(item.mainPdfUrl || '').toLowerCase().split('#')[0].split('?')[0].replace(/\/+$/, '');
      if (mKey && mKey === urlBase) return { doi: item.doi || '', title: item.title || '' };
      if (pii && item.ids?.pii && item.ids.pii === pii) return { doi: item.doi || '', title: item.title || '' };
      if ((item.supplements || []).some((s) => String(s.url || '').toLowerCase().split('#')[0].split('?')[0].replace(/\/+$/, '') === urlBase)) {
        return { doi: item.doi || '', title: item.title || '' };
      }
    }
  } catch {
    // ignore
  }
  return { doi: '', title: '' };
}

async function refreshTabLibraryBadge(tab, force = false) {
  if (!tab?.id || !tab.url || batchRunning) return;
  const stored = await chrome.storage.local.get(['serverUrl']);
  const serverUrl = (stored.serverUrl || DEFAULT_SERVER).replace(/\/+$/, '');

  if (isNonAcademicUrlBg(tab.url, serverUrl)) {
    await setTabLibraryBadge(tab.id, 'none');
    return;
  }

  const cacheHit = tabStatusCache.get(tab.url);
  if (!force && cacheHit && Date.now() - cacheHit.ts < TAB_STATUS_CACHE_TTL_MS) {
    await setTabLibraryBadge(tab.id, cacheHit.status, cacheHit.title);
    return;
  }

  let doi = '';
  let title = '';
  const directPdf = isLikelyPdfUrl(tab.url);

  try {
    const [{ result }] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: quickProbePageForStatus,
    });
    if (result) {
      if (!result.hasAcademicMeta && !result.isPdf && !directPdf) {
        tabStatusCache.set(tab.url, { status: 'none', title: '', ts: Date.now() });
        await setTabLibraryBadge(tab.id, 'none');
        return;
      }
      doi = result.doi || '';
      title = result.title || '';
    }
  } catch {
    // Chrome PDF viewer tabs block script injection — extract DOI from URL or session cache
    const dm = tab.url.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
    if (dm) {
      doi = dm[0].replace(/(?:\.full)?\.pdf$/i, '').replace(/[.,;)\]]+$/, '');
    }
  }

  if (!doi && !title && directPdf) {
    const cachedMeta = await lookupCachedMetaForUrlBg(tab.url);
    doi = cachedMeta.doi;
    title = cachedMeta.title;
  }

  if (!doi && !title) {
    tabStatusCache.set(tab.url, { status: 'none', title: '', ts: Date.now() });
    await setTabLibraryBadge(tab.id, 'none');
    return;
  }

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 1600);
  try {
    const qs = new URLSearchParams();
    if (doi) qs.set('doi', doi);
    if (title) qs.set('title', title);
    const resp = await fetch(`${serverUrl}/api/clipper/status?${qs.toString()}`, {
      signal: ctrl.signal,
    });
    if (!resp.ok) return;
    const data = await resp.json();
    if (!data?.enabled) return;
    const ep = data.existing_paper;
    const status = ep ? (ep.has_pdf ? 'downloaded' : 'needs_pdf') : 'none';
    const epTitle = ep?.title || title || '';
    tabStatusCache.set(tab.url, { status, title: epTitle, ts: Date.now() });
    if (tabStatusCache.size > 120) {
      const firstKey = tabStatusCache.keys().next().value;
      if (firstKey) tabStatusCache.delete(firstKey);
    }
    await setTabLibraryBadge(tab.id, status, epTitle);
  } catch {
    // IterLit server offline — leave badge untouched
  } finally {
    clearTimeout(timer);
  }
}

function isLikelyPdfUrl(url) {
  if (!url || !/^https?:\/\//i.test(url)) return false;
  return (
    /\.pdf(?:[?#]|$)/i.test(url) ||
    /\/doi\/(?:pdf|pdfdirect)\//i.test(url) ||
    /\/article-pdf\//i.test(url) ||
    /\/pdfft(?:[?#]|$)/i.test(url) ||
    /pdf\.sciencedirectassets\.com\//i.test(url) ||
    /arxiv\.org\/pdf\//i.test(url) ||
    /\/article\/file\?[^#]*type=printable/i.test(url)
  );
}

function getSessionStore() {
  return chrome.storage.session || chrome.storage.local;
}

async function recordTabNavigation(tabId, url) {
  if (!tabId || !url || !/^https?:\/\//i.test(url)) return;
  try {
    const store = getSessionStore();
    const data = await store.get([TAB_HISTORY_KEY]);
    const hist = data[TAB_HISTORY_KEY] && typeof data[TAB_HISTORY_KEY] === 'object' ? data[TAB_HISTORY_KEY] : {};
    const key = String(tabId);
    const prev = hist[key] || {};
    if (isLikelyPdfUrl(url)) {
      // Preserve the last non-PDF article page this tab visited right before opening the PDF!
      const prevArticle =
        prev.currentUrl && !isLikelyPdfUrl(prev.currentUrl)
          ? prev.currentUrl
          : prev.prevNonPdfUrl || '';
      hist[key] = {
        currentUrl: url,
        prevNonPdfUrl: prevArticle,
        updatedAt: Date.now(),
      };
    } else {
      hist[key] = {
        currentUrl: url,
        prevNonPdfUrl: url,
        updatedAt: Date.now(),
      };
    }
    // Keep map bounded to latest 60 tabs
    const entries = Object.entries(hist);
    if (entries.length > 60) {
      entries.sort((a, b) => (b[1]?.updatedAt || 0) - (a[1]?.updatedAt || 0));
      const trimmed = Object.fromEntries(entries.slice(0, 60));
      await store.set({ [TAB_HISTORY_KEY]: trimmed });
    } else {
      await store.set({ [TAB_HISTORY_KEY]: hist });
    }
  } catch {
    // ignore storage errors
  }
}

async function getTabReferrer(tabId) {
  if (!tabId) return '';
  try {
    const store = getSessionStore();
    const data = await store.get([TAB_HISTORY_KEY]);
    const hist = data[TAB_HISTORY_KEY] || {};
    const entry = hist[String(tabId)];
    if (entry?.prevNonPdfUrl && !isLikelyPdfUrl(entry.prevNonPdfUrl)) {
      return entry.prevNonPdfUrl;
    }
  } catch {
    // ignore
  }
  return '';
}

chrome.tabs.onUpdated.addListener((tabId, changeInfo, tab) => {
  const url = changeInfo.url || (changeInfo.status === 'complete' ? tab?.url : '');
  if (url && /^https?:\/\//i.test(url)) {
    void recordTabNavigation(tabId, url);
  }
  if (changeInfo.status === 'complete' && tab?.url) {
    void refreshTabLibraryBadge(tab, false);
  }
});

chrome.tabs.onActivated.addListener(async ({ tabId }) => {
  try {
    const tab = await chrome.tabs.get(tabId);
    if (tab?.url) {
      void refreshTabLibraryBadge(tab, false);
    }
  } catch {
    // ignore
  }
});

chrome.tabs.onRemoved.addListener(async (tabId) => {
  try {
    const store = getSessionStore();
    const data = await store.get([TAB_HISTORY_KEY]);
    const hist = data[TAB_HISTORY_KEY];
    if (hist && String(tabId) in hist) {
      delete hist[String(tabId)];
      await store.set({ [TAB_HISTORY_KEY]: hist });
    }
  } catch {
    // ignore
  }
});

async function getQueue() {
  const data = await chrome.storage.local.get([QUEUE_KEY]);
  return Array.isArray(data[QUEUE_KEY]) ? data[QUEUE_KEY] : [];
}

async function setQueue(items) {
  await chrome.storage.local.set({ [QUEUE_KEY]: items });
  await updateBadge(items.length);
  if (items.length > 0) {
    chrome.alarms.create(ALARM_NAME, { periodInMinutes: 1 });
  } else {
    chrome.alarms.clear(ALARM_NAME);
  }
}

async function updateBadge(count) {
  try {
    await chrome.action.setBadgeText({ text: count > 0 ? String(count) : '' });
    if (count > 0) {
      await chrome.action.setBadgeBackgroundColor({ color: '#4f46e5' });
    }
  } catch {
    // ignore
  }
}

function guessFilename(url, fallback = 'document.pdf') {
  try {
    const u = new URL(url);
    const seg = decodeURIComponent(u.pathname.split('/').pop() || '');
    if (seg && /\.pdf$/i.test(seg)) return seg;
    if (seg && seg.length > 2) return `${seg.replace(/[^A-Za-z0-9._-]/g, '_')}.pdf`;
  } catch {
    // ignore
  }
  return fallback;
}

function extractHtmlPdfRedirect(htmlText, baseUrl) {
  if (!htmlText || htmlText.length > 350000) return '';
  const patterns = [
    /<meta[^>]+http-equiv=["']?refresh["']?[^>]+content=["'][^"']*url=([^"'\s>]+)/i,
    /<(?:iframe|embed)[^>]+src=["']([^"']+\.pdf[^"']*)["']/i,
    /["'](https:\/\/pdf\.sciencedirectassets\.com\/[^"']+)["']/i,
  ];
  for (const re of patterns) {
    const m = htmlText.match(re);
    if (m && m[1]) {
      try {
        const nextUrl = new URL(m[1].replace(/&amp;/g, '&'), baseUrl).href;
        if (/^https?:\/\//i.test(nextUrl) && nextUrl !== baseUrl) return nextUrl;
      } catch {
        // ignore
      }
    }
  }
  return '';
}

async function fetchPdfBlob(url, allowRedirectHop = true) {
  try {
    const resp = await fetch(url, { credentials: 'include', redirect: 'follow' });
    if (!resp.ok) return null;
    const blob = await resp.blob();
    if (!blob || blob.size < 256) return null;
    const head = new Uint8Array(await blob.slice(0, 1024).arrayBuffer());
    const sig = String.fromCharCode(...head);
    if (sig.includes('%PDF-') && blob.size >= 1024) {
      return { blob, filename: guessFilename(resp.url || url) };
    }
    if (allowRedirectHop && blob.size < 350000) {
      const html = await blob.text();
      const nextUrl = extractHtmlPdfRedirect(html, resp.url || url);
      if (nextUrl) {
        return fetchPdfBlob(nextUrl, false);
      }
    }
    return null;
  } catch {
    return null;
  }
}

let flushing = false;

async function flushQueue() {
  if (flushing) return { synced: 0, remaining: (await getQueue()).length };
  const items = await getQueue();
  if (items.length === 0) {
    await updateBadge(0);
    return { synced: 0, remaining: 0 };
  }

  flushing = true;
  let synced = 0;
  try {
    const stored = await chrome.storage.local.get(['serverUrl']);
    const serverUrl = (stored.serverUrl || DEFAULT_SERVER).replace(/\/+$/, '');

    // Quick health/clipper check before iterating
    let statusOk = false;
    try {
      const resp = await fetch(`${serverUrl}/api/clipper/status`);
      if (resp.ok) {
        const st = await resp.json();
        statusOk = Boolean(st && st.enabled);
      }
    } catch {
      statusOk = false;
    }

    if (!statusOk) {
      return { synced: 0, remaining: items.length };
    }

    const remaining = [];
    for (const item of items) {
      try {
        const form = new FormData();
        form.append('metadata_json', JSON.stringify(item.metadata || {}));
        if (item.collection_id) form.append('collection_id', item.collection_id);
        form.append('tags_json', JSON.stringify(item.tags || []));

        if (item.mainPdfUrl) {
          const mainPdf = await fetchPdfBlob(item.mainPdfUrl);
          if (mainPdf) {
            form.append('main_pdf', mainPdf.blob, mainPdf.filename);
          }
        }
        for (const sUrl of item.supplementUrls || []) {
          const sPdf = await fetchPdfBlob(sUrl);
          if (sPdf) {
            form.append('supplement_pdfs', sPdf.blob, sPdf.filename);
          }
        }

        const resp = await fetch(`${serverUrl}/api/clipper/import`, {
          method: 'POST',
          body: form,
        });
        if (resp.ok) {
          synced += 1;
        } else {
          remaining.push(item);
        }
      } catch {
        remaining.push(item);
      }
    }

    await setQueue(remaining);
    return { synced, remaining: remaining.length };
  } finally {
    flushing = false;
  }
}

chrome.runtime.onInstalled.addListener(async () => {
  const items = await getQueue();
  await updateBadge(items.length);
  if (items.length > 0) {
    chrome.alarms.create(ALARM_NAME, { periodInMinutes: 1 });
  }
});

chrome.runtime.onStartup.addListener(async () => {
  const items = await getQueue();
  await updateBadge(items.length);
  if (items.length > 0) {
    chrome.alarms.create(ALARM_NAME, { periodInMinutes: 1 });
    void flushQueue();
  }
});

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm.name === ALARM_NAME) {
    void flushQueue();
  }
});

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg?.type === 'LITREADER_QUEUE_ADD' && msg.item) {
    (async () => {
      const items = await getQueue();
      items.push({ ...msg.item, queued_at: new Date().toISOString() });
      await setQueue(items);
      sendResponse({ ok: true, count: items.length });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_QUEUE_FLUSH') {
    (async () => {
      const res = await flushQueue();
      sendResponse({ ok: true, ...res });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_QUEUE_COUNT') {
    (async () => {
      const items = await getQueue();
      sendResponse({ ok: true, count: items.length });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_GET_TAB_REFERRER') {
    (async () => {
      const prevNonPdfUrl = await getTabReferrer(msg.tabId);
      sendResponse({ ok: true, prevNonPdfUrl });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_BATCH_START' && msg.job) {
    void startBatchImportJob(msg.job);
    sendResponse({ ok: true });
    return false;
  }
  if (msg?.type === 'LITREADER_BATCH_STATE') {
    (async () => {
      const state = await getBatchState();
      sendResponse({ ok: true, state });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_BATCH_CLEAR') {
    (async () => {
      await setBatchState(null);
      const q = await getQueue();
      await updateBadge(q.length);
      sendResponse({ ok: true });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_SET_TAB_BADGE') {
    (async () => {
      const tabIds = Array.isArray(msg.tabIds) ? msg.tabIds : msg.tabId ? [msg.tabId] : [];
      if (msg.clearCache) tabStatusCache.clear();
      for (const tid of tabIds) {
        await setTabLibraryBadge(tid, msg.status || 'none', msg.title || '');
      }
      sendResponse({ ok: true });
    })();
    return true;
  }
  if (msg?.type === 'LITREADER_RESOLVE_PDF_VIA_TAB' && msg.url) {
    (async () => {
      const res = await resolvePdfViaRealTab(msg.url, msg.openerTabId || null);
      if (res.ok && res.blob) {
        const buf = await res.blob.arrayBuffer();
        const bytes = new Uint8Array(buf);
        let binary = '';
        const chunk = 0x8000;
        for (let i = 0; i < bytes.length; i += chunk) {
          binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
        }
        sendResponse({ ok: true, base64: btoa(binary), filename: res.filename || 'paper.pdf' });
      } else {
        sendResponse({
          ok: false,
          needsUserAction: Boolean(res.needsUserAction),
          userTabId: res.userTabId || null,
          reason: res.reason || 'Could not resolve PDF',
        });
      }
    })();
    return true;
  }
  return false;
});

/* ---------------- Background Batch Tab Import Runner ---------------- */
function base64ToPdfBlobBg(b64) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Blob([bytes], { type: 'application/pdf' });
}

/** Self-contained page-context PDF fetch injected into an open tab as same-origin Referer fallback. */
async function fetchPdfInPageContextBg(url) {
  const tryFetch = async (targetUrl, allowHop) => {
    const resp = await fetch(targetUrl, { credentials: 'include' });
    if (!resp.ok) return { ok: false, reason: `HTTP ${resp.status}` };
    const buf = await resp.arrayBuffer();
    const bytes = new Uint8Array(buf);
    if (bytes.length < 256) return { ok: false, reason: 'File too small' };
    const head = String.fromCharCode(...bytes.slice(0, Math.min(1024, bytes.length)));
    if (!head.includes('%PDF-')) {
      if (allowHop && bytes.length < 350000) {
        const html = new TextDecoder('utf-8', { fatal: false }).decode(bytes);
        const patterns = [
          /<meta[^>]+http-equiv=["']?refresh["']?[^>]+content=["'][^"']*url=([^"'\s>]+)/i,
          /<(?:iframe|embed)[^>]+src=["']([^"']+\.pdf[^"']*)["']/i,
          /["'](https:\/\/pdf\.sciencedirectassets\.com\/[^"']+)["']/i,
        ];
        for (const re of patterns) {
          const m = html.match(re);
          if (m && m[1]) {
            try {
              const nextUrl = new URL(m[1].replace(/&amp;/g, '&'), resp.url || targetUrl).href;
              if (/^https?:\/\//i.test(nextUrl) && nextUrl !== (resp.url || targetUrl)) {
                return tryFetch(nextUrl, false);
              }
            } catch {
              // ignore
            }
          }
        }
      }
      return { ok: false, reason: 'Publisher returned HTML / verification page instead of PDF' };
    }
    if (bytes.length < 1000) return { ok: false, reason: 'File too small' };
    let binary = '';
    const chunk = 0x8000;
    for (let i = 0; i < bytes.length; i += chunk) {
      binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
    }
    const cd = resp.headers.get('content-disposition') || '';
    const fnMatch = cd.match(/filename\*?=(?:UTF-8'')?["']?([^"';\r\n]+)/i);
    let filename = fnMatch ? decodeURIComponent(fnMatch[1].trim()) : '';
    if (!filename) {
      try {
        filename = decodeURIComponent(new URL(resp.url || targetUrl).pathname.split('/').pop() || '');
      } catch {
        filename = '';
      }
    }
    if (!filename || !filename.toLowerCase().endsWith('.pdf')) {
      filename = `${filename || 'paper'}.pdf`;
    }
    return { ok: true, base64: btoa(binary), filename };
  };
  try {
    return await tryFetch(url, true);
  } catch (err) {
    return { ok: false, reason: String(err) };
  }
}

async function fetchPdfForBatch(url, candidateTabIds = []) {
  const direct = await fetchPdfBlob(url, true);
  if (direct) return { ok: true, ...direct };

  const seen = new Set();
  for (const tid of candidateTabIds) {
    if (!tid || seen.has(tid)) continue;
    seen.add(tid);
    try {
      const [{ result }] = await chrome.scripting.executeScript({
        target: { tabId: tid },
        func: fetchPdfInPageContextBg,
        args: [url],
      });
      if (result && result.ok && result.base64) {
        return {
          ok: true,
          blob: base64ToPdfBlobBg(result.base64),
          filename: result.filename,
        };
      }
    } catch {
      // Tab closed or PDF viewer script-blocked
    }
  }
  return { ok: false, reason: 'blocked or HTML page' };
}

/**
 * Normalize a publisher PDF URL for inline tab viewing (stripping forced attachment download
 * flags so Chrome renders the PDF inline without cluttering the user's Downloads folder).
 */
function normalizeInlinePdfNavUrl(rawUrl) {
  try {
    const u = new URL(rawUrl);
    if (/\/doi\/epdf\//i.test(u.pathname)) {
      u.pathname = u.pathname.replace(/\/doi\/epdf\//i, '/doi/pdf/');
    }
    if (u.searchParams.get('download') === 'true' || u.searchParams.get('download') === '1') {
      u.searchParams.delete('download');
    }
    return u.href;
  } catch {
    return rawUrl;
  }
}

/** Read-only probe injected into a temporary PDF tab to detect resolved PDFs vs login/verification gates. */
function probeResolvedPdfTab() {
  const href = window.location.href;
  const title = (document.title || '').toLowerCase();
  const bodySnippet = ((document.body?.innerText || '').slice(0, 1500)).toLowerCase();

  // Detect human-verification / CAPTCHA / anti-bot gates (never bypass — stop and hand off to user!)
  const hasCaptchaFrame = Boolean(
    document.querySelector(
      'iframe[src*="challenges.cloudflare"], iframe[src*="recaptcha"], iframe[src*="hcaptcha"], iframe[src*="turnstile"], #challenge-running, #cf-challenge-running, .cf-turnstile, .g-recaptcha, .h-captcha'
    )
  );
  const hasChallengeText =
    /just a moment|verify you are human|confirm you are human|attention required|checking your browser|robot check|are you a robot|human verification/.test(
      `${title} ${bodySnippet}`
    );
  if (hasCaptchaFrame || hasChallengeText) {
    return { isChallenge: true, isLogin: false, isPdfDoc: false, embeddedPdfUrl: '' };
  }

  // Detect institutional / publisher login prompt (hand off to user to sign in!)
  const hasPasswordInput = Boolean(document.querySelector('input[type="password"]'));
  const hasLoginTitle =
    /\b(?:sign in|log in|login|shibboleth|openathens|single sign-on|institutional access|wayf)\b/.test(
      title
    );
  if (hasPasswordInput || hasLoginTitle) {
    return { isChallenge: false, isLogin: true, isPdfDoc: false, embeddedPdfUrl: '' };
  }

  // Detect direct PDF document or embedded PDF viewer frame
  const isPdfDoc =
    document.contentType === 'application/pdf' ||
    Boolean(document.querySelector('embed[type="application/pdf"]'));

  let embeddedPdfUrl = '';
  const embedEl =
    document.querySelector('embed[type="application/pdf"][src]') ||
    document.querySelector('iframe[src*=".pdf" i]') ||
    document.querySelector('iframe[src*="sciencedirectassets.com" i]') ||
    document.querySelector('object[type="application/pdf"][data]');
  if (embedEl) {
    const raw = embedEl.getAttribute('src') || embedEl.getAttribute('data') || '';
    if (raw && !raw.startsWith('about:') && !raw.startsWith('javascript:')) {
      try {
        embeddedPdfUrl = new URL(raw, href).href;
      } catch {
        embeddedPdfUrl = '';
      }
    }
  }
  if (!embeddedPdfUrl) {
    const html = (document.documentElement?.innerHTML || '').slice(0, 200000);
    const mSd = html.match(/["'](https:\/\/pdf\.sciencedirectassets\.com\/[^"']+)["']/i);
    if (mSd && mSd[1]) {
      embeddedPdfUrl = mSd[1].replace(/&amp;/g, '&');
    }
  }

  return { isChallenge: false, isLogin: false, isPdfDoc, embeddedPdfUrl };
}

/**
 * When a direct background `fetch(pdfUrl)` fails (e.g., ScienceDirect `pdfft` JS redirect to a
 * signed CDN PDF URL, or publisher requiring top-level navigation cookies), open the PDF URL in
 * a quiet background Chrome tab so Chrome resolves legitimate publisher redirects natively.
 *
 * Strictly hands off to the user (leaving the tab open without clicking or bypassing anything)
 * if a login screen or human-verification / CAPTCHA page is encountered.
 */
async function resolvePdfViaRealTab(rawPdfUrl, openerTabId = null, timeoutMs = 11000) {
  if (!rawPdfUrl || !/^https?:\/\//i.test(rawPdfUrl)) {
    return { ok: false, reason: 'Invalid PDF URL' };
  }
  const navUrl = normalizeInlinePdfNavUrl(rawPdfUrl);
  let tempTab = null;
  try {
    const createOpts = { url: navUrl, active: false };
    if (openerTabId) createOpts.openerTabId = openerTabId;
    tempTab = await chrome.tabs.create(createOpts);
  } catch (err) {
    return { ok: false, reason: `Could not open background tab: ${String(err)}` };
  }

  const tempTabId = tempTab.id;
  let keepTabOpenForUser = false;

  const isChallengeOrLoginUrl = (u = '', t = '') => {
    const low = `${u} ${t}`.toLowerCase();
    if (/just a moment|verify you are human|attention required|captcha|cf_chl/.test(low)) {
      return 'challenge';
    }
    if (/shibboleth|openathens|\/idp\/|\/login|\/signin|sign in|log in/.test(low)) {
      return 'login';
    }
    return '';
  };

  try {
    return await new Promise((resolve) => {
      let settled = false;
      let checking = false;

      const finish = (outcome) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        chrome.tabs.onUpdated.removeListener(onUpdated);
        chrome.tabs.onRemoved.removeListener(onRemoved);
        resolve(outcome);
      };

      const inspectTab = async (tab) => {
        if (settled || checking || !tab) return;
        checking = true;
        try {
          const curUrl = tab.url || '';
          const curTitle = tab.title || '';

          const quickGate = isChallengeOrLoginUrl(curUrl, curTitle);
          if (quickGate) {
            keepTabOpenForUser = true;
            finish({
              ok: false,
              needsUserAction: true,
              userTabId: tempTabId,
              reason:
                quickGate === 'challenge'
                  ? 'Verification required — click ↗ to view tab'
                  : 'Institutional sign-in required — click ↗ to sign in',
            });
            return;
          }

          // If tab navigated directly to a signed PDF CDN or .pdf URL, try fetching immediately!
          if (curUrl && (isLikelyPdfUrl(curUrl) || curUrl !== navUrl)) {
            const directTry = await fetchPdfBlob(curUrl, false);
            if (directTry) {
              finish({ ok: true, ...directTry });
              return;
            }
          }

          if (tab.status !== 'complete') return;

          // Tab finished loading: probe DOM for PDF viewer, embedded PDF URL, or login/verification gate
          let probe = null;
          try {
            const [{ result }] = await chrome.scripting.executeScript({
              target: { tabId: tempTabId },
              func: probeResolvedPdfTab,
            });
            probe = result;
          } catch {
            // Chrome's built-in PDF viewer blocks executeScript once the PDF has loaded!
            if (curUrl && /^https?:\/\//i.test(curUrl)) {
              const directTry = await fetchPdfBlob(curUrl, true);
              if (directTry) {
                finish({ ok: true, ...directTry });
                return;
              }
            }
          }

          if (probe?.isChallenge || probe?.isLogin) {
            keepTabOpenForUser = true;
            finish({
              ok: false,
              needsUserAction: true,
              userTabId: tempTabId,
              reason: probe.isChallenge
                ? 'Verification required — click ↗ to view tab'
                : 'Institutional sign-in required — click ↗ to sign in',
            });
            return;
          }

          const targetPdf = probe?.embeddedPdfUrl || (probe?.isPdfDoc ? curUrl : '');
          if (targetPdf && /^https?:\/\//i.test(targetPdf)) {
            const fetched = await fetchPdfForBatch(targetPdf, [tempTabId, openerTabId]);
            if (fetched.ok && fetched.blob) {
              finish(fetched);
              return;
            }
          }
        } finally {
          checking = false;
        }
      };

      const onUpdated = (tid, changeInfo, tab) => {
        if (tid !== tempTabId || settled) return;
        if (changeInfo.url || changeInfo.status === 'complete' || changeInfo.title) {
          void inspectTab(tab);
        }
      };

      const onRemoved = (tid) => {
        if (tid === tempTabId) {
          finish({ ok: false, reason: 'Temporary PDF tab was closed' });
        }
      };

      chrome.tabs.onUpdated.addListener(onUpdated);
      chrome.tabs.onRemoved.addListener(onRemoved);

      const timer = setTimeout(() => {
        finish({ ok: false, reason: 'Timed out waiting for publisher PDF redirect' });
      }, timeoutMs);
    });
  } finally {
    if (tempTabId && !keepTabOpenForUser) {
      try {
        await chrome.tabs.remove(tempTabId);
      } catch {
        // already closed
      }
    }
  }
}

async function getBatchState() {
  try {
    const store = getSessionStore();
    const data = await store.get([BATCH_STATE_KEY]);
    return data[BATCH_STATE_KEY] || null;
  } catch {
    return null;
  }
}

async function setBatchState(state) {
  try {
    const store = getSessionStore();
    if (!state) {
      await store.remove([BATCH_STATE_KEY]);
    } else {
      await store.set({ [BATCH_STATE_KEY]: state });
    }
  } catch {
    // ignore
  }
}

let batchRunning = false;

async function discoverMainPdfFromArticleUrlBg(articleUrl) {
  if (!articleUrl || !/^https?:\/\//i.test(articleUrl) || isLikelyPdfUrl(articleUrl)) return '';
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 4000);
  try {
    const resp = await fetch(articleUrl, { credentials: 'include', redirect: 'follow', signal: ctrl.signal });
    if (!resp.ok) return '';
    const html = (await resp.text()).slice(0, 250000);
    const metaM =
      html.match(/<meta[^>]+name=["'](?:citation_pdf_url|bepress_citation_pdf_url)["'][^>]+content=["']([^"']+)["']/i) ||
      html.match(/<meta[^>]+content=["']([^"']+)["'][^>]+name=["'](?:citation_pdf_url|bepress_citation_pdf_url)["']/i);
    if (metaM && metaM[1]) {
      return new URL(metaM[1].replace(/&amp;/g, '&'), resp.url || articleUrl).href;
    }
    const sdM = html.match(/["'](https:\/\/pdf\.sciencedirectassets\.com\/[^"']+)["']/i);
    if (sdM && sdM[1]) return sdM[1].replace(/&amp;/g, '&');
  } catch {
    // ignore
  } finally {
    clearTimeout(timer);
  }
  return '';
}

async function startBatchImportJob(job) {
  if (batchRunning) return;
  const items = Array.isArray(job?.items) ? job.items : [];
  if (items.length === 0) return;

  batchRunning = true;
  const serverUrl = (job.serverUrl || DEFAULT_SERVER).replace(/\/+$/, '');
  const collectionId = job.collectionId || '';
  const tags = Array.isArray(job.tags) ? job.tags : [];
  const includeSupplements = job.includeSupplements !== false;
  const offlineMode = Boolean(job.offlineMode);

  const state = {
    running: true,
    startedAt: Date.now(),
    finishedAt: null,
    total: items.length,
    completed: 0,
    savedCount: 0,
    partialCount: 0,
    failedCount: 0,
    items: {},
  };
  for (const it of items) {
    state.items[it.key] = { status: 'queued', message: 'Waiting…' };
  }
  await setBatchState(state);

  try {
    for (let i = 0; i < items.length; i += 1) {
      const it = items[i];
      try {
        await chrome.action.setBadgeText({ text: `${i + 1}/${items.length}` });
        await chrome.action.setBadgeBackgroundColor({ color: '#4f46e5' });
      } catch {
        // ignore
      }

      if (offlineMode) {
        state.items[it.key] = { status: 'running', message: 'Queueing offline…' };
        await setBatchState(state);
        try {
          const q = await getQueue();
          q.push({
            metadata: it.metadata || {},
            collection_id: collectionId,
            tags,
            mainPdfUrl: it.mainPdfUrl || '',
            supplementUrls: includeSupplements
              ? (it.supplements || []).filter((s) => s.defaultChecked !== false).map((s) => s.url)
              : [],
            queued_at: new Date().toISOString(),
          });
          await setQueue(q);
          state.savedCount += 1;
          state.items[it.key] = { status: 'saved', message: 'Queued for IterLit' };
        } catch (err) {
          state.failedCount += 1;
          state.items[it.key] = { status: 'error', message: `Queue failed: ${String(err)}` };
        }
        state.completed += 1;
        await setBatchState(state);
        continue;
      }

      try {
        const form = new FormData();
        form.append('metadata_json', JSON.stringify(it.metadata || {}));
        if (collectionId) form.append('collection_id', collectionId);
        form.append('tags_json', JSON.stringify(tags));

        let mainBlocked = false;
        let mainBlockMsg = '';
        let userActionTabId = null;
        let fetchedMain = false;
        let skippedSupps = 0;

        let mainPdfUrl = it.mainPdfUrl || '';
        if (!mainPdfUrl && it.metadata?.url && !isLikelyPdfUrl(it.metadata.url)) {
          state.items[it.key] = { status: 'running', message: 'Finding PDF link…' };
          await setBatchState(state);
          mainPdfUrl = await discoverMainPdfFromArticleUrlBg(it.metadata.url);
        }

        if (mainPdfUrl) {
          state.items[it.key] = { status: 'running', message: 'Fetching main PDF…' };
          await setBatchState(state);
          let pdfRes = await fetchPdfForBatch(mainPdfUrl, [it.pdfTabId, it.tabId, it.companionTabId]);
          if (!pdfRes.ok) {
            // Automatic real-tab PDF redirect resolution (handles ScienceDirect pdfft / CDN redirects)
            state.items[it.key] = { status: 'running', message: 'Resolving PDF via background tab…' };
            await setBatchState(state);
            pdfRes = await resolvePdfViaRealTab(mainPdfUrl, it.tabId || it.companionTabId || null);
          }
          if (pdfRes.ok && pdfRes.blob) {
            form.append('main_pdf', pdfRes.blob, pdfRes.filename);
            fetchedMain = true;
          } else {
            mainBlocked = true;
            mainBlockMsg = pdfRes.reason || '';
            if (pdfRes.userTabId) userActionTabId = pdfRes.userTabId;
          }
        }

        const suppList = includeSupplements
          ? (it.supplements || []).filter((s) => s.defaultChecked !== false)
          : [];
        for (let sIdx = 0; sIdx < suppList.length; sIdx += 1) {
          const s = suppList[sIdx];
          state.items[it.key] = {
            status: 'running',
            message: `Fetching supplement ${sIdx + 1}/${suppList.length}…`,
          };
          await setBatchState(state);
          const prefTabs = s.isCurrentTab
            ? [it.pdfTabId, it.tabId]
            : [it.companionTabId, it.tabId, it.pdfTabId];
          const sRes = await fetchPdfForBatch(s.url, prefTabs);
          if (sRes.ok && sRes.blob) {
            form.append('supplement_pdfs', sRes.blob, sRes.filename);
          } else {
            skippedSupps += 1;
          }
        }

        state.items[it.key] = { status: 'running', message: 'Uploading to IterLit…' };
        await setBatchState(state);

        const resp = await fetch(`${serverUrl}/api/clipper/import`, {
          method: 'POST',
          body: form,
        });
        if (!resp.ok) {
          const errTxt = await resp.text();
          throw new Error(errTxt || `HTTP ${resp.status}`);
        }
        const data = await resp.json();
        const suppSaved = Number(data.supplements_saved || 0);
        const suppNote = suppSaved > 0 ? ` + ${suppSaved} supp${suppSaved > 1 ? 's' : ''}` : '';

        if (mainBlocked) {
          state.partialCount += 1;
          state.items[it.key] = {
            status: 'partial',
            userTabId: userActionTabId,
            message: mainBlockMsg
              ? `${mainBlockMsg}${suppNote}`
              : `Main PDF blocked${suppNote} — click ↗ to open tab & view PDF directly`,
          };
          for (const tid of [it.tabId, it.pdfTabId, it.companionTabId]) {
            if (tid) void setTabLibraryBadge(tid, 'needs_pdf', it.title || '');
          }
        } else if (data.attached_to_existing && data.main_pdf_saved) {
          state.savedCount += 1;
          state.items[it.key] = {
            status: 'saved',
            message: `Attached PDF${suppNote}${skippedSupps ? ` (${skippedSupps} supp blocked)` : ''}`,
          };
          tabStatusCache.clear();
          for (const tid of [it.tabId, it.pdfTabId, it.companionTabId]) {
            if (tid) void setTabLibraryBadge(tid, 'downloaded', it.title || '');
          }
        } else if (data.main_pdf_saved || fetchedMain) {
          state.savedCount += 1;
          state.items[it.key] = {
            status: 'saved',
            message: `Saved PDF${suppNote}${skippedSupps ? ` (${skippedSupps} supp blocked)` : ''}`,
          };
          tabStatusCache.clear();
          for (const tid of [it.tabId, it.pdfTabId, it.companionTabId]) {
            if (tid) void setTabLibraryBadge(tid, 'downloaded', it.title || '');
          }
        } else if (suppSaved > 0) {
          state.savedCount += 1;
          state.items[it.key] = {
            status: 'saved',
            message: `Linked ${suppSaved} supplement${suppSaved > 1 ? 's' : ''}`,
          };
        } else {
          state.partialCount += 1;
          state.items[it.key] = {
            status: 'partial',
            message: 'Saved metadata only (no direct PDF found — click ↗ to open PDF tab)',
          };
          for (const tid of [it.tabId, it.pdfTabId, it.companionTabId]) {
            if (tid) void setTabLibraryBadge(tid, 'needs_pdf', it.title || '');
          }
        }
      } catch (err) {
        state.failedCount += 1;
        state.items[it.key] = {
          status: 'error',
          message: `Failed: ${String(err).slice(0, 120)}`,
        };
      }

      state.completed += 1;
      await setBatchState(state);
    }
  } finally {
    state.running = false;
    state.finishedAt = Date.now();
    await setBatchState(state);
    batchRunning = false;
    const q = await getQueue();
    await updateBadge(q.length);
  }
}
