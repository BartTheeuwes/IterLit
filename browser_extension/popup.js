/*
 * IterLit Web Clipper — Popup Controller (Manifest V3)
 *
 * Runs inside the user's authenticated browser session:
 *  1. Inspects the active tab for bibliographic metadata (Highwire, Dublin Core, JSON-LD, DOI)
 *     plus main PDF and supplementary PDF links (or detects a direct PDF tab).
 *  2. Handshakes with the local IterLit API (`GET /api/clipper/status`) to check if
 *     Web Clipper is enabled in Settings and whether the paper already exists in your Library.
 *  3. Downloads selected PDF(s) using the browser's legitimate authenticated session
 *     (`credentials: 'include'`) and uploads them directly to `POST /api/clipper/import`.
 */

const DEFAULT_SERVER = 'http://127.0.0.1:8000';
const ARTICLE_CACHE_KEY = 'litreader_recent_articles_v1';
const BATCH_STATE_KEY = 'litreader_batch_state_v1';
const ARTICLE_CACHE_TTL_MS = 45 * 60 * 1000;

const $ = (id) => document.getElementById(id);

let serverUrl = DEFAULT_SERVER;
let activeTab = null;
let companionTabId = null;
let scraped = null;
let serverReady = false;
let clipperDisabledBySettings = false;
let currentMode = 'single';
let singleExistingPaper = null;
let singleExistingSupplements = [];
let batchItems = [];
let batchScanned = false;
let batchScanning = false;
let batchJobState = null;
let hideDownloadedInBatch = false;

const NON_ACADEMIC_HOSTS = [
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

function isNonAcademicUrl(url, localServerUrl = DEFAULT_SERVER) {
  if (!url || !/^https?:\/\//i.test(url)) return true;
  if (isLikelyPdfUrl(url)) return false;
  try {
    const u = new URL(url);
    const srv = new URL(localServerUrl);
    if (u.origin === srv.origin) return true;
    const h = u.hostname.toLowerCase();
    if (h === 'localhost' || h === '127.0.0.1') return true;
    if (NON_ACADEMIC_HOSTS.some((bad) => h === bad || h.endsWith(`.${bad}`) || h.includes(bad))) {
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

function isScrapedAcademicPaper(res) {
  if (!res) return false;
  if (res.isDirectPdf) return true;
  if (res.doi && /^10\.\d{4,9}\//.test(res.doi)) return true;
  if (res.mainPdfUrl) return true;
  if (Array.isArray(res.supplements) && res.supplements.length > 0) return true;
  if ((res.extendedDataCount || 0) > 0) return true;
  if (res.authors && (res.journal || res.year)) return true;
  return false;
}

/**
 * Deduplicate and merge scraped open tabs into one clean paper row per unique article:
 *  - Pairs open PDF tabs with their companion article tabs (combining PDF tab's `mainPdfUrl`
 *    with the article tab's metadata + supplementary PDFs!).
 *  - Hydrates standalone PDF tabs from recent session cache when available.
 */
function dedupeAndMergeBatchTabs(rawEntries, cachedArticles = []) {
  const articles = rawEntries.filter((e) => e.scraped && !e.scraped.isDirectPdf);
  const pdfs = rawEntries.filter((e) => e.scraped && e.scraped.isDirectPdf);

  const usedArticleTabIds = new Set();
  const merged = [];

  // 1. Start from each open direct PDF tab and attach its matching open article tab (or cached article)
  for (const pe of pdfs) {
    const pdfUrl = pe.tab.url || pe.scraped.pageUrl || '';
    const pdfKey = normalizeUrlKey(pdfUrl);
    const pdfIds = extractPaperIdentifiers(pdfUrl, pe.scraped.doi || '');

    let matchedArtEntry = null;
    // Prefer direct openerTabId first
    if (pe.tab.openerTabId) {
      const opener = articles.find((ae) => ae.tab.id === pe.tab.openerTabId);
      if (opener) {
        const aIds = extractPaperIdentifiers(opener.scraped.pageUrl || '', opener.scraped.doi || '');
        if (
          strongIdsMatch(pdfIds, aIds) ||
          (opener.scraped.mainPdfUrl && normalizeUrlKey(opener.scraped.mainPdfUrl) === pdfKey) ||
          (opener.scraped.supplements || []).some((s) => normalizeUrlKey(s.url) === pdfKey) ||
          (pdfIds.publisherGroup && pdfIds.publisherGroup === aIds.publisherGroup && !hasConflictingStrongId(pdfIds, aIds))
        ) {
          matchedArtEntry = opener;
        }
      }
    }
    // Otherwise match any open article tab by strong identifier or URL
    if (!matchedArtEntry) {
      matchedArtEntry = articles.find((ae) => {
        const aIds = extractPaperIdentifiers(ae.scraped.pageUrl || '', ae.scraped.doi || '');
        if (ae.scraped.mainPdfUrl && normalizeUrlKey(ae.scraped.mainPdfUrl) === pdfKey) return true;
        if ((ae.scraped.supplements || []).some((s) => normalizeUrlKey(s.url) === pdfKey)) return true;
        return strongIdsMatch(pdfIds, aIds);
      }) || null;
    }

    let finalScraped = pe.scraped;
    let companionTid = null;
    if (matchedArtEntry) {
      usedArticleTabIds.add(matchedArtEntry.tab.id);
      companionTid = matchedArtEntry.tab.id;
      finalScraped = mergePdfTabWithCompanion(pe.scraped, {
        article: matchedArtEntry.scraped,
        tabId: matchedArtEntry.tab.id,
        sourceLabel: 'open companion article tab',
      });
    } else {
      // Check session article cache (Layer 2) for standalone PDF tabs
      const cachedMatch = (cachedArticles || []).find((entry) => {
        const aIds = entry.ids || extractPaperIdentifiers(entry.pageUrl || '', entry.doi || '');
        if (entry.mainPdfUrl && normalizeUrlKey(entry.mainPdfUrl) === pdfKey) return true;
        if ((entry.supplements || []).some((s) => normalizeUrlKey(s.url) === pdfKey)) return true;
        return strongIdsMatch(pdfIds, aIds);
      });
      if (cachedMatch) {
        finalScraped = mergePdfTabWithCompanion(pe.scraped, {
          article: cachedMatch,
          tabId: null,
          sourceLabel: 'recent article page',
        });
      }
    }

    merged.push({
      key: `tab_${pe.tab.id}`,
      tabId: pe.tab.id,
      pdfTabId: pe.tab.id,
      companionTabId: companionTid,
      scraped: finalScraped,
      ids: extractPaperIdentifiers(finalScraped.pageUrl || pdfUrl, finalScraped.doi || ''),
      checked: true,
      existingPaper: null,
      existingStatus: 'new',
    });
  }

  // 2. Add remaining open article tabs that weren't paired with an open PDF tab
  for (const ae of articles) {
    if (usedArticleTabIds.has(ae.tab.id)) continue;
    const aIds = extractPaperIdentifiers(ae.scraped.pageUrl || ae.tab.url || '', ae.scraped.doi || '');
    // Skip duplicate open tabs of the exact same article
    const dup = merged.some(
      (m) =>
        normalizeUrlKey(m.scraped.pageUrl) === normalizeUrlKey(ae.scraped.pageUrl) ||
        (hasAnyStrongId(aIds) && strongIdsMatch(m.ids, aIds))
    );
    if (dup) continue;
    merged.push({
      key: `tab_${ae.tab.id}`,
      tabId: ae.tab.id,
      pdfTabId: null,
      companionTabId: ae.tab.id,
      scraped: ae.scraped,
      ids: aIds,
      checked: true,
      existingPaper: null,
      existingStatus: 'new',
    });
  }

  return merged;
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

function normalizeUrlKey(url) {
  if (!url) return '';
  try {
    const u = new URL(url);
    return `${u.origin}${u.pathname}`.replace(/\/+$/, '').toLowerCase();
  } catch {
    return String(url).split('#')[0].split('?')[0].replace(/\/+$/, '').toLowerCase();
  }
}

function getPublisherGroup(url) {
  try {
    const h = new URL(url).hostname.toLowerCase();
    if (
      h.includes('sciencedirect') ||
      h.includes('cell.com') ||
      h.includes('els-cdn.com') ||
      h.includes('elsevier')
    ) {
      return 'elsevier';
    }
    if (h.includes('nature.com') || h.includes('springer')) return 'springernature';
    if (h.includes('biorxiv.org') || h.includes('medrxiv.org')) return 'cshl';
    if (h.includes('science.org') || h.includes('sciencemag.org')) return 'aaas';
    if (h.includes('wiley.com')) return 'wiley';
    if (h.includes('pnas.org')) return 'pnas';
    if (h.includes('oup.com')) return 'oup';
    if (h.includes('biologists.com')) return 'biologists';
    if (h.includes('plos.org')) return 'plos';
    if (h.includes('elifesciences.org')) return 'elife';
    if (h.includes('nih.gov') || h.includes('europepmc.org')) return 'pmc';
    if (h.includes('arxiv.org')) return 'arxiv';
    return h.replace(/^www\./, '');
  } catch {
    return '';
  }
}

function extractPaperIdentifiers(url, explicitDoi = '') {
  const u = String(url || '');
  const ids = {
    doi: '',
    doiBase: '',
    pii: '',
    natureId: '',
    natureTriple: '',
    pmcId: '',
    elifeId: '',
    arxivId: '',
    biologistsId: '',
    publisherGroup: getPublisherGroup(u),
  };

  // DOI (from explicit metadata or URL)
  const rawDoi = explicitDoi || (u.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i) || [''])[0];
  if (rawDoi) {
    const cleaned = rawDoi
      .replace(/^https?:\/\/(?:dx\.)?doi\.org\//i, '')
      .replace(/(?:\.full)?\.pdf$/i, '')
      .replace(/\/(?:pdf|epdf|full|abs|abstract|supplementary-material)$/i, '')
      .replace(/[.,;)\]]+$/, '')
      .toLowerCase();
    ids.doi = cleaned;
    ids.doiBase = cleaned.replace(/v\d+$/i, '');
  }

  // ScienceDirect / Cell Press PII (compact or hyphenated S0092-8674(26)01196-7)
  const piiCompact = u.match(/(?:\/pii\/|\/article\/|1-s2\.0-|pii=|\/)(S[0-9]{15,17}[0-9X]?)/i);
  if (piiCompact) {
    ids.pii = piiCompact[1].toUpperCase();
  } else {
    const piiHyph = u.match(/(S\d{4}-\d{4}\(\d{2}\)\d{5}-[0-9X])/i);
    if (piiHyph) {
      ids.pii = piiHyph[1].replace(/[-()]/g, '').toUpperCase();
    }
  }

  // Nature / Springer slug + numeric triple (matches s41586-024-07069-w with 41586_2024_7069_MOESM1_ESM.pdf!)
  const natSlug = u.match(/\/articles\/(s\d{4,5}-\d{3}-\d{4,5}-[a-z0-9]+)/i);
  if (natSlug) {
    ids.natureId = natSlug[1].toLowerCase();
  } else {
    const natGeneric = u.match(/nature\.com\/articles\/([a-z0-9-]+?)(?:_reference)?(?:\.pdf|[/?#]|$)/i);
    if (natGeneric) ids.natureId = natGeneric[1].toLowerCase();
  }
  const natTriple1 = u.match(/s(\d{4,5})-0?(\d{2,4})-0?(\d{3,6})-[a-z0-9]/i);
  const natTriple2 = u.match(/(\d{4,5})_(\d{4})_0?(\d{3,6})_(?:MOESM|Fig|Article)/i);
  if (natTriple1) {
    const yr = natTriple1[2].length === 2 ? `20${natTriple1[2]}` : natTriple1[2].length === 3 ? `2${natTriple1[2]}` : natTriple1[2];
    ids.natureTriple = `${natTriple1[1]}_${yr}_${parseInt(natTriple1[3], 10)}`;
  } else if (natTriple2) {
    ids.natureTriple = `${natTriple2[1]}_${natTriple2[2]}_${parseInt(natTriple2[3], 10)}`;
  }

  // PMC ID
  const pmcM = u.match(/\b(PMC\d{5,})\b/i);
  if (pmcM) ids.pmcId = pmcM[1].toUpperCase();

  // eLife article number
  const elifeM = u.match(/elifesciences\.org\/articles\/(\d{4,})/i);
  if (elifeM) ids.elifeId = elifeM[1];

  // arXiv ID
  const arxivM = u.match(/arxiv\.org\/(?:abs|pdf|html)\/(\d{4}\.\d{4,5})/i);
  if (arxivM) ids.arxivId = arxivM[1];

  // Company of Biologists article ID (dev201234, jcs..., dmm..., bio..., jeb...)
  const bioM = u.match(/biologists\.com\/[^/]+\/article(?:-pdf)?\/[^?#]*?\b((?:dev|jcs|dmm|bio|jeb)\d{5,})\b/i);
  if (bioM) ids.biologistsId = bioM[1].toLowerCase();

  return ids;
}

function hasAnyStrongId(ids) {
  return Boolean(
    ids &&
      (ids.doi ||
        ids.pii ||
        ids.natureId ||
        ids.natureTriple ||
        ids.pmcId ||
        ids.elifeId ||
        ids.arxivId ||
        ids.biologistsId)
  );
}

function hasConflictingStrongId(a, b) {
  if (!a || !b) return false;
  if (a.pii && b.pii && a.pii !== b.pii) return true;
  if (a.pmcId && b.pmcId && a.pmcId !== b.pmcId) return true;
  if (a.elifeId && b.elifeId && a.elifeId !== b.elifeId) return true;
  if (a.arxivId && b.arxivId && a.arxivId !== b.arxivId) return true;
  if (a.biologistsId && b.biologistsId && a.biologistsId !== b.biologistsId) return true;
  if (a.natureId && b.natureId && a.natureId !== b.natureId) return true;
  if (
    a.doiBase &&
    b.doiBase &&
    a.doiBase !== b.doiBase &&
    !a.doiBase.startsWith(b.doiBase) &&
    !b.doiBase.startsWith(a.doiBase)
  ) {
    return true;
  }
  return false;
}

function strongIdsMatch(a, b) {
  if (!a || !b) return false;
  if (a.pii && b.pii && a.pii === b.pii) return true;
  if (a.natureId && b.natureId && a.natureId === b.natureId) return true;
  if (a.natureTriple && b.natureTriple && a.natureTriple === b.natureTriple) return true;
  if (a.pmcId && b.pmcId && a.pmcId === b.pmcId) return true;
  if (a.elifeId && b.elifeId && a.elifeId === b.elifeId) return true;
  if (a.arxivId && b.arxivId && a.arxivId === b.arxivId) return true;
  if (a.biologistsId && b.biologistsId && a.biologistsId === b.biologistsId) return true;
  if (
    a.doiBase &&
    b.doiBase &&
    (a.doiBase === b.doiBase || a.doiBase.startsWith(b.doiBase) || b.doiBase.startsWith(a.doiBase))
  ) {
    return true;
  }
  return false;
}

function getSessionStore() {
  return chrome.storage.session || chrome.storage.local;
}

async function cacheArticleScrape(tabId, art) {
  if (!art || art.isDirectPdf || !art.pageUrl || !/^https?:\/\//i.test(art.pageUrl)) return;
  try {
    const store = getSessionStore();
    const data = await store.get([ARTICLE_CACHE_KEY]);
    const now = Date.now();
    const list = (Array.isArray(data[ARTICLE_CACHE_KEY]) ? data[ARTICLE_CACHE_KEY] : []).filter(
      (item) => item && now - (item.cachedAt || 0) < ARTICLE_CACHE_TTL_MS
    );
    const key = normalizeUrlKey(art.pageUrl);
    const filtered = list.filter((item) => normalizeUrlKey(item.pageUrl) !== key);
    filtered.unshift({
      cachedAt: now,
      tabId: tabId || null,
      pageUrl: art.pageUrl,
      title: art.title || '',
      doi: art.doi || '',
      journal: art.journal || '',
      year: art.year || null,
      authors: art.authors || '',
      authors_list: Array.isArray(art.authors_list) ? art.authors_list.slice(0, 60) : [],
      abstract: (art.abstract || '').slice(0, 4000),
      pmid: art.pmid || '',
      volume: art.volume || '',
      issue: art.issue || '',
      pages: art.pages || '',
      mainPdfUrl: art.mainPdfUrl || '',
      mainPdfLabel: art.mainPdfLabel || '',
      supplements: Array.isArray(art.supplements) ? art.supplements.slice(0, 20) : [],
      extendedDataCount: art.extendedDataCount || 0,
      ids: extractPaperIdentifiers(art.pageUrl, art.doi || ''),
    });
    await store.set({ [ARTICLE_CACHE_KEY]: filtered.slice(0, 25) });
  } catch {
    // ignore storage errors
  }
}

async function getCachedArticles() {
  try {
    const store = getSessionStore();
    const data = await store.get([ARTICLE_CACHE_KEY]);
    const now = Date.now();
    return (Array.isArray(data[ARTICLE_CACHE_KEY]) ? data[ARTICLE_CACHE_KEY] : []).filter(
      (item) => item && now - (item.cachedAt || 0) < ARTICLE_CACHE_TTL_MS
    );
  } catch {
    return [];
  }
}

function deriveCompanionArticleUrls(pdfUrl, explicitDoi = '', referrerUrl = '') {
  const candidates = [];
  const seen = new Set();
  const add = (url, mode = 'article') => {
    if (!url || !/^https?:\/\//i.test(url)) return;
    const norm = url.split('#')[0];
    if (seen.has(norm) || isLikelyPdfUrl(norm)) return;
    seen.add(norm);
    candidates.push({ url: norm, mode });
  };

  if (referrerUrl && !isLikelyPdfUrl(referrerUrl)) {
    add(referrerUrl, 'article');
  }

  let u;
  try {
    u = new URL(pdfUrl);
  } catch {
    return candidates;
  }
  const host = u.hostname.toLowerCase();
  const path = u.pathname;
  const ids = extractPaperIdentifiers(pdfUrl, explicitDoi);

  // Nature: /articles/s41586-024-07069-w.pdf or _reference.pdf -> /articles/s41586-024-07069-w
  if (host.includes('nature.com')) {
    const m = path.match(/^(\/articles\/[a-z0-9-]+?)(?:_reference)?\.pdf$/i);
    if (m) add(`${u.origin}${m[1]}`);
  }

  // SpringerLink: /content/pdf/10.1007/...pdf -> /article/10.1007/...
  if (host.includes('springer.com')) {
    const m = path.match(/^\/content\/pdf\/(10\.\d{4,9}\/.+?)\.pdf$/i);
    if (m) add(`${u.origin}/article/${m[1]}`);
  }

  // bioRxiv / medRxiv: /content/10.1101/...v1.full.pdf -> article page + .supplementary-material tab
  if (host.includes('biorxiv.org') || host.includes('medrxiv.org')) {
    const m = path.match(/^(\/content\/(?:early\/\d+\/\d+\/\d+\/)?10\.(?:1101|64898)\/[^/?#]+?)(?:\.full)?\.pdf$/i);
    if (m) {
      add(`${u.origin}${m[1]}`, 'article');
      add(`${u.origin}${m[1]}.supplementary-material`, 'supp_tab');
    } else if (ids.doi) {
      add(`${u.origin}/content/${ids.doi}`, 'article');
      add(`${u.origin}/content/${ids.doi}.supplementary-material`, 'supp_tab');
    }
  }

  // Science / Wiley / PNAS / Atypon: /doi/(pdf|epdf|pdfdirect|reader)/10.xxxx/... -> /doi/10.xxxx/...
  const atyponM = path.match(/^\/doi\/(?:pdf|epdf|pdfdirect|reader)\/(10\.\d{4,9}\/[^?#]+)/i);
  if (atyponM) {
    const cleanDoi = atyponM[1].replace(/\.pdf$/i, '');
    add(`${u.origin}/doi/${cleanDoi}`);
    add(`${u.origin}/doi/full/${cleanDoi}`);
  }

  // ScienceDirect / Cell Press PII -> ScienceDirect article page
  if (ids.pii) {
    if (host.includes('cell.com')) {
      add(`https://www.cell.com/action/showFullText?pii=${ids.pii}`);
    }
    add(`https://www.sciencedirect.com/science/article/pii/${ids.pii}`);
  }

  // PubMed Central (PMC)
  if (ids.pmcId) {
    if (host.includes('pmc.ncbi.nlm.nih.gov')) {
      add(`https://pmc.ncbi.nlm.nih.gov/articles/${ids.pmcId}/`);
    } else if (host.includes('ncbi.nlm.nih.gov')) {
      add(`https://www.ncbi.nlm.nih.gov/pmc/articles/${ids.pmcId}/`);
    } else {
      add(`https://pmc.ncbi.nlm.nih.gov/articles/${ids.pmcId}/`);
    }
  }

  // eLife
  if (ids.elifeId) {
    add(`https://elifesciences.org/articles/${ids.elifeId}`);
  }

  // PLOS: /article/file?id=10.1371/...&type=printable -> /article?id=10.1371/...
  if (host.includes('plos.org') && path.includes('/article/file')) {
    const pid = u.searchParams.get('id');
    if (pid) {
      add(`${u.origin}${path.replace(/\/article\/file$/i, '/article')}?id=${encodeURIComponent(pid)}`);
    }
  }

  // Oxford Academic / Company of Biologists / Silverchair: /<journal>/article-pdf/<v>/<i>/<id>/... -> /<journal>/article/<v>/<i>/<id>
  if (path.includes('/article-pdf/')) {
    const scM = path.match(/^(.*)\/article-pdf\/([^/]+)\/([^/]+)\/([^/]+)/i);
    if (scM) {
      add(`${u.origin}${scM[1]}/article/${scM[2]}/${scM[3]}/${scM[4]}`);
    }
  }

  // arXiv
  if (ids.arxivId) {
    add(`https://arxiv.org/abs/${ids.arxivId}`);
  }

  // Generic DOI resolver fallback (handles any other publisher whose PDF URL contains a DOI)
  if (ids.doi) {
    add(`https://doi.org/${ids.doi}`);
  }

  return candidates;
}

/**
 * Parse a fetched HTML article page (or bioRxiv supplementary-material page) in memory using
 * DOMParser (never executes scripts or loads subresources!) and extract metadata + supplement links.
 */
function extractArticleFromParsedHtml(htmlText, pageUrl) {
  const parser = new DOMParser();
  const doc = parser.parseFromString(htmlText, 'text/html');

  const getMeta = (names) => {
    for (const n of names) {
      const el =
        doc.querySelector(`meta[name="${n}" i]`) ||
        doc.querySelector(`meta[property="${n}" i]`);
      if (el && el.content && el.content.trim()) return el.content.trim();
    }
    return '';
  };

  const getMetaAll = (names) => {
    const vals = [];
    for (const n of names) {
      doc.querySelectorAll(`meta[name="${n}" i]`).forEach((el) => {
        if (el.content && el.content.trim()) vals.push(el.content.trim());
      });
    }
    return vals;
  };

  let title = getMeta(['citation_title', 'dc.title', 'og:title', 'twitter:title']);
  let doi = getMeta(['citation_doi', 'dc.identifier', 'prism.doi', 'bepress_citation_doi']);
  let journal = getMeta(['citation_journal_title', 'prism.publicationName', 'dc.source']);
  let dateStr = getMeta(['citation_publication_date', 'citation_date', 'dc.date', 'prism.publicationDate']);
  let abstractText = getMeta(['citation_abstract', 'dc.description', 'description', 'og:description']);
  let authorsList = getMetaAll(['citation_author', 'dc.creator']);
  let pmid = getMeta(['citation_pmid']);
  let volume = getMeta(['citation_volume', 'prism.volume']);
  let issue = getMeta(['citation_issue', 'prism.number']);
  const firstPage = getMeta(['citation_firstpage', 'prism.startingPage']);
  const lastPage = getMeta(['citation_lastpage', 'prism.endingPage']);
  const pages = firstPage && lastPage ? `${firstPage}–${lastPage}` : firstPage;

  try {
    const ldScripts = doc.querySelectorAll('script[type="application/ld+json"]');
    for (const sc of ldScripts) {
      const parsed = JSON.parse(sc.textContent || '{}');
      const items = Array.isArray(parsed) ? parsed : [parsed];
      for (const it of items) {
        if (!it || typeof it !== 'object') continue;
        if (!title && it.headline) title = String(it.headline);
        if (!title && it.name) title = String(it.name);
        if (!doi && it.identifier && String(it.identifier).includes('10.')) {
          doi = String(it.identifier);
        }
        if (!doi && it.sameAs && String(it.sameAs).includes('doi.org/10.')) {
          doi = String(it.sameAs);
        }
        if (authorsList.length === 0 && Array.isArray(it.author)) {
          authorsList = it.author
            .map((a) => (typeof a === 'string' ? a : a?.name || ''))
            .filter(Boolean);
        }
      }
    }
  } catch {
    // ignore
  }

  const doiMatch = (doi || '').match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
  if (doiMatch) {
    doi = doiMatch[0].replace(/[.,;)\]]+$/, '');
  } else {
    const urlDoi = pageUrl.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
    if (urlDoi) {
      doi = urlDoi[0].replace(/[.,;)\]]+$/, '');
    } else {
      const doiLink = doc.querySelector('a[href*="doi.org/10."]');
      const lm = doiLink?.getAttribute('href')?.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
      doi = lm ? lm[0].replace(/[.,;)\]]+$/, '') : '';
    }
  }

  const yrMatch = (dateStr || '').match(/\b(19\d{2}|20\d{2})\b/);
  const year = yrMatch ? parseInt(yrMatch[1], 10) : null;

  if (!title) {
    const h1 = doc.querySelector('h1');
    title = (h1?.textContent || doc.title || '').replace(/\s+/g, ' ').trim();
  }

  authorsList = authorsList
    .map((a) => {
      const s = a.replace(/\s+/g, ' ').trim();
      if (s.includes(',')) {
        const [last, first] = s.split(',', 2).map((x) => x.trim());
        if (last && first) return `${first} ${last}`;
      }
      return s;
    })
    .filter(Boolean);

  const authors =
    authorsList.length <= 4
      ? authorsList.join(', ')
      : `${authorsList.slice(0, 3).join(', ')}, … ${authorsList[authorsList.length - 1]}`;

  const absUrl = (u) => {
    if (!u) return '';
    try {
      return new URL(u, pageUrl).href;
    } catch {
      return '';
    }
  };

  let mainPdfUrl = absUrl(getMeta(['citation_pdf_url', 'bepress_citation_pdf_url']));
  if (mainPdfUrl && /\/doi\/epdf\//i.test(mainPdfUrl)) {
    mainPdfUrl = mainPdfUrl.replace(/\/doi\/epdf\//i, '/doi/pdf/');
  }

  const extendedDataItems = [];
  const seenEd = new Set();
  doc.querySelectorAll('a[href*="/figures/"]').forEach((a) => {
    const txt = (a.textContent || '').replace(/\s+/g, ' ').trim();
    const hasEdImg = Boolean(a.getAttribute('data-supp-info-image'));
    if (/^Extended\s+Data\s+Fig/i.test(txt) || (hasEdImg && /extended\s+data/i.test(txt))) {
      const href = absUrl(a.getAttribute('href') || '');
      if (href && !seenEd.has(href)) {
        seenEd.add(href);
        extendedDataItems.push({ url: href, label: txt.slice(0, 72) });
      }
    }
  });

  const SUPP_RE =
    /(?:^|[_\-\s/.])(?:supp(?:lement(?:al|ary)?)?|extended\s+data|supporting\s+info(?:rmation)?|moesm\d*|mmc\d+|document\s*s\d+|table\s*s\d+|figure\s*s\d+|fig\s*s\d+|si\s*appendix|additional\s+file|appendix|esm|sm\.pdf|media-\d+)(?:$|[_\-\s/.?#])/i;
  const OTHER_NON_FIG_RE =
    /\b(?:reporting\s+summary|peer\s+review|editorial\s+policy|checklist|transparency|conflict\s+of\s+interest|author\s+checklist)\b/i;
  const COMBINED_RE =
    /\b(?:article\s+plus\s+supp(?:lement(?:al|ary)?)?|merged\s+pdf|combined\s+(?:article|pdf)|main\s+(?:text|article)\s*(?:\+|and)\s*supp)/i;
  const GENERIC_LINK_RE =
    /^(?:download(?:\s*:\s*download)?\s*(?:acrobat\s*)?pdf(?:\s*file)?|view\s*pdf|download\s*pdf|full\s*text\s*pdf|article\s*pdf|get\s*pdf|open\s*pdf|pdf|click\s+here\s+for\s+additional\s+data\s+file)(?:\s*\([^)]*\))?$/i;

  const pageIds = extractPaperIdentifiers(pageUrl, doi);
  const FOREIGN_SECTION_SEL = [
    '#recommended-articles',
    '#citing-articles',
    '#references',
    '#bibliography',
    '.RecommendedArticles',
    '.RelatedArticles',
    '.CitingArticles',
    '.References',
    '.references',
    '.reference',
    '.bib-reference',
    '.bibliography',
    '.ref-list',
    '[id*="recommend" i]',
    '[class*="recommend" i]',
    '[id*="related-article" i]',
    '[class*="related-article" i]',
    '[id*="citing" i]',
    '[class*="citing-article" i]',
    '[class*="reference-list" i]',
    '[class*="References" i]',
    'section[aria-label*="Reference" i]',
    'section[aria-label*="Recommend" i]',
    'section[aria-label*="Citing" i]',
  ].join(', ');

  const isForeign = (a, href) => {
    if (pageIds.pii) {
      const mPii = href.match(/\/(?:pii|article)\/(S[A-Z0-9-]{8,})/i);
      if (mPii && mPii[1].replace(/-/g, '').toUpperCase() !== pageIds.pii) return true;
      const mEis = href.match(/\b(S\d{15,17}[X\d]?)\b/i);
      if (mEis && mEis[1].toUpperCase() !== pageIds.pii) return true;
    }
    if (pageIds.natureId) {
      const mNat = href.match(/\/articles\/([a-z0-9-]+?)(?:\.pdf|[/?#]|$)/i);
      if (mNat && mNat[1].toLowerCase() !== pageIds.natureId) return true;
    }
    if (pageIds.doiBase) {
      const mDoi = href.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
      if (mDoi) {
        const ld = mDoi[0].replace(/[.,;)\]]+$/, '').toLowerCase();
        if (ld !== pageIds.doiBase && !ld.startsWith(pageIds.doiBase) && !pageIds.doiBase.startsWith(ld)) {
          return true;
        }
      }
    }
    if (a.closest(FOREIGN_SECTION_SEL)) return true;
    return false;
  };

  const suppCandidates = [];
  const seenSupps = new Set();
  const mainKey = normalizeUrlKey(mainPdfUrl);

  for (const a of Array.from(doc.querySelectorAll('a[href]'))) {
    const href = absUrl(a.getAttribute('href') || '');
    if (!href || !href.startsWith('http')) continue;
    if (isForeign(a, href)) continue;

    const text = (a.textContent || a.getAttribute('aria-label') || a.getAttribute('title') || '')
      .replace(/\s+/g, ' ')
      .trim();
    const lowHref = href.toLowerCase();
    const lowText = text.toLowerCase();
    if (/\.(?:csv|xlsx?|tsv|zip|gz|tar|mp4|mov|avi|docx?|pptx?|txt|xml)(?:[?#]|$)/i.test(lowHref)) {
      continue;
    }
    const looksPdf =
      /\.pdf(?:[?#]|$)/i.test(lowHref) ||
      lowHref.includes('/pdf/') ||
      lowHref.includes('/pdfft') ||
      lowHref.includes('pdfdirect') ||
      lowHref.includes('download=true') ||
      /\bpdf\b/i.test(lowText);
    if (!looksPdf) continue;

    let label = text.replace(/\(\s*download\s*pdf\s*\)/gi, '').replace(/\s+/g, ' ').trim();
    if (!label || GENERIC_LINK_RE.test(label)) {
      const box = a.closest(
        '.download-link-wrapper, .attachment, .appendix-item, .supplementary-material, .supp-item, [class*="supplement" i], [class*="appendix" i], .highwire-markup, li, tr, dd, figure, div'
      );
      if (box) {
        const capEl = box.querySelector('.captions, .caption, .description, figcaption, h4, h3, p');
        const capTxt = (capEl && !capEl.contains(a) ? capEl.textContent : '')
          .replace(/\s+/g, ' ')
          .trim();
        if (capTxt && capTxt.length >= 4 && capTxt.length <= 180 && !GENERIC_LINK_RE.test(capTxt)) {
          label = capTxt;
        }
      }
      if (!label || GENERIC_LINK_RE.test(label)) {
        try {
          label = decodeURIComponent(new URL(href).pathname.split('/').pop() || '') || 'Supplementary PDF';
        } catch {
          label = 'Supplementary PDF';
        }
      }
    }

    const lowLabel = label.toLowerCase();
    const isCombined = COMBINED_RE.test(lowLabel) || COMBINED_RE.test(lowText);
    const isOtherDoc = OTHER_NON_FIG_RE.test(lowLabel) || OTHER_NON_FIG_RE.test(lowText) || OTHER_NON_FIG_RE.test(lowHref);
    const isSupp =
      SUPP_RE.test(lowLabel) ||
      SUPP_RE.test(lowText) ||
      SUPP_RE.test(lowHref) ||
      pageUrl.includes('.supplementary-material') ||
      isOtherDoc ||
      isCombined;

    const normalizedHref = /\/doi\/epdf\//i.test(href) ? href.replace(/\/doi\/epdf\//i, '/doi/pdf/') : href;
    const dedupeKey = normalizeUrlKey(normalizedHref);
    if (dedupeKey !== mainKey && !seenSupps.has(dedupeKey) && suppCandidates.length < 20) {
      if (isSupp || !mainPdfUrl) {
        if (!mainPdfUrl && !isSupp) {
          mainPdfUrl = normalizedHref;
          continue;
        }
        seenSupps.add(dedupeKey);
        suppCandidates.push({
          url: normalizedHref,
          label: label.slice(0, 96),
          kind: isCombined ? 'combo' : isOtherDoc ? 'other' : 'supp',
          defaultChecked: !isOtherDoc && !isCombined && isSupp,
        });
      }
    }
  }

  return {
    pageUrl,
    isDirectPdf: false,
    title,
    doi,
    journal,
    year,
    authors,
    authors_list: authorsList,
    abstract: abstractText.slice(0, 4000),
    pmid,
    volume,
    issue,
    pages,
    mainPdfUrl,
    mainPdfLabel: mainPdfUrl ? 'Published article PDF' : '',
    supplements: suppCandidates,
    extendedDataCount: extendedDataItems.length,
  };
}

async function fetchHtmlWithTimeout(url, timeoutMs = 5500) {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const resp = await fetch(url, {
      credentials: 'include',
      redirect: 'follow',
      signal: ctrl.signal,
    });
    if (!resp.ok) return null;
    const ct = (resp.headers.get('content-type') || '').toLowerCase();
    if (ct && !ct.includes('html') && !ct.includes('xml') && !ct.includes('text/plain')) {
      return null;
    }
    const html = await resp.text();
    if (!html || html.length < 400) return null;
    // Skip obvious bot-challenge interstitial pages (never bypass—simply skip)
    if (/<title>\s*(?:just a moment|attention required|access denied|robot check)/i.test(html)) {
      return null;
    }
    return { html, finalUrl: resp.url || url };
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

/** Merge extra bioRxiv / medRxiv `.supplementary-material` PDF links into an article scrape. */
async function enrichBiorxivSupplements(articleObj) {
  if (!articleObj?.pageUrl) return articleObj;
  let u;
  try {
    u = new URL(articleObj.pageUrl);
  } catch {
    return articleObj;
  }
  const host = u.hostname.toLowerCase();
  if (!host.includes('biorxiv.org') && !host.includes('medrxiv.org')) return articleObj;
  if (u.pathname.includes('.supplementary-material')) return articleObj;

  const basePath = u.pathname
    .replace(/(?:\.full)?\.pdf$/i, '')
    .replace(/\.(?:full|abstract|article-info|article-metrics)$/i, '')
    .replace(/\/+$/, '');
  if (!basePath.includes('/content/')) return articleObj;

  const suppTabUrl = `${u.origin}${basePath}.supplementary-material`;
  const fetched = await fetchHtmlWithTimeout(suppTabUrl, 4500);
  if (!fetched) return articleObj;
  const parsed = extractArticleFromParsedHtml(fetched.html, fetched.finalUrl);
  if (!parsed?.supplements?.length) return articleObj;

  const existingKeys = new Set(
    (articleObj.supplements || []).map((s) => normalizeUrlKey(s.url))
  );
  if (articleObj.mainPdfUrl) existingKeys.add(normalizeUrlKey(articleObj.mainPdfUrl));

  const merged = [...(articleObj.supplements || [])];
  for (const s of parsed.supplements) {
    const k = normalizeUrlKey(s.url);
    if (!existingKeys.has(k) && merged.length < 20) {
      existingKeys.add(k);
      merged.push(s);
    }
  }
  return { ...articleObj, supplements: merged };
}

function setCompanionNote(text, isLoading = false) {
  const el = $('companionNote');
  if (!el) return;
  if (!text) {
    el.className = 'companion-note hidden';
    el.textContent = '';
    return;
  }
  el.className = isLoading ? 'companion-note loading' : 'companion-note';
  el.textContent = text;
}

/**
 * 3-Layer Companion Article Lookup for Direct PDF Tabs:
 *   Layer 1: Already-open companion article tab (openerTabId or matching ID in current window) — zero network fetch!
 *   Layer 2: Recent article session cache (from clicking Clipper on the article page earlier)
 *   Layer 3: Derive & fetch companion article HTML (including bioRxiv .supplementary-material) via browser cookies
 */
async function resolveCompanionArticleForPdfTab(pdfTab, pdfScraped) {
  const pdfUrl = pdfTab?.url || pdfScraped?.pageUrl || '';
  if (!pdfUrl) return null;
  const pdfKey = normalizeUrlKey(pdfUrl);
  const pdfIds = extractPaperIdentifiers(pdfUrl, pdfScraped?.doi || '');

  const matchesArticle = (art, isDirectOpener = false) => {
    if (!art || art.isDirectPdf) return false;
    const artIds = art.ids || extractPaperIdentifiers(art.pageUrl || '', art.doi || '');
    // 1. Direct PDF URL matches article's mainPdfUrl or one of its supplement URLs
    if (art.mainPdfUrl && normalizeUrlKey(art.mainPdfUrl) === pdfKey) return true;
    if ((art.supplements || []).some((s) => normalizeUrlKey(s.url) === pdfKey)) return true;
    // 2. Strong bibliographic/publisher identifier match
    if (strongIdsMatch(pdfIds, artIds)) return true;
    // 3. Direct opener tab on the same publisher family when no conflicting IDs exist (handles opaque signed CDN URLs)
    if (
      isDirectOpener &&
      pdfIds.publisherGroup &&
      artIds.publisherGroup &&
      pdfIds.publisherGroup === artIds.publisherGroup &&
      !hasConflictingStrongId(pdfIds, artIds) &&
      (art.title || art.doi || (art.supplements && art.supplements.length > 0))
    ) {
      return true;
    }
    return false;
  };

  // --- Layer 1: Inspect already-open companion article tab(s) in this window ---
  try {
    const windowTabs = await chrome.tabs.query({ currentWindow: true });
    const candTabs = [];
    const seenTabIds = new Set([pdfTab.id]);

    // Prioritize openerTabId first
    if (pdfTab.openerTabId && !seenTabIds.has(pdfTab.openerTabId)) {
      const opener = windowTabs.find((t) => t.id === pdfTab.openerTabId);
      if (opener && opener.url && /^https?:\/\//i.test(opener.url) && !isLikelyPdfUrl(opener.url)) {
        candTabs.push({ tab: opener, isOpener: true });
        seenTabIds.add(opener.id);
      }
    }

    // Next, any other open non-PDF tab whose URL shares a strong identifier with the PDF URL
    for (const t of windowTabs) {
      if (!t.id || seenTabIds.has(t.id) || !t.url || !/^https?:\/\//i.test(t.url)) continue;
      if (isLikelyPdfUrl(t.url)) continue;
      const tIds = extractPaperIdentifiers(t.url);
      if (strongIdsMatch(pdfIds, tIds)) {
        candTabs.push({ tab: t, isOpener: false });
        seenTabIds.add(t.id);
      }
    }

    for (const { tab: ct, isOpener } of candTabs.slice(0, 4)) {
      try {
        const [{ result }] = await chrome.scripting.executeScript({
          target: { tabId: ct.id },
          func: scrapeActivePage,
        });
        if (result && !result.isDirectPdf && matchesArticle(result, isOpener)) {
          const enriched = await enrichBiorxivSupplements(result);
          return {
            article: enriched,
            tabId: ct.id,
            sourceLabel: 'open companion article tab',
          };
        }
      } catch {
        // Tab might not be scriptable; continue to next layer
      }
    }
  } catch {
    // ignore tabs query errors
  }

  // --- Layer 2: Check recent article session cache ---
  const cached = await getCachedArticles();
  for (const entry of cached) {
    const isRelatedTab =
      entry.tabId && (entry.tabId === pdfTab.id || entry.tabId === pdfTab.openerTabId);
    if (matchesArticle(entry, Boolean(isRelatedTab))) {
      const enriched = await enrichBiorxivSupplements(entry);
      return {
        article: enriched,
        tabId: null,
        sourceLabel: 'recent article page',
      };
    }
  }

  // --- Layer 3: Derive companion article URL(s) and fetch+parse HTML via browser cookies ---
  let referrerUrl = '';
  try {
    const refRes = await chrome.runtime.sendMessage({
      type: 'LITREADER_GET_TAB_REFERRER',
      tabId: pdfTab.id,
    });
    referrerUrl = refRes?.prevNonPdfUrl || '';
  } catch {
    referrerUrl = '';
  }

  const derived = deriveCompanionArticleUrls(pdfUrl, pdfScraped?.doi || '', referrerUrl);
  let bestArticle = null;
  const extraSuppUrls = derived.filter((c) => c.mode === 'supp_tab');
  const articleCands = derived.filter((c) => c.mode === 'article');

  for (const cand of articleCands.slice(0, 3)) {
    const fetched = await fetchHtmlWithTimeout(cand.url, 5500);
    if (!fetched) continue;
    const parsed = extractArticleFromParsedHtml(fetched.html, fetched.finalUrl);
    if (!parsed) continue;
    const parsedIds = extractPaperIdentifiers(parsed.pageUrl, parsed.doi || '');
    if (hasConflictingStrongId(pdfIds, parsedIds)) continue;
    if (parsed.title || parsed.doi || (parsed.supplements && parsed.supplements.length > 0)) {
      bestArticle = parsed;
      break;
    }
  }

  // Merge bioRxiv/medRxiv .supplementary-material tab if applicable
  if (extraSuppUrls.length > 0) {
    for (const sc of extraSuppUrls.slice(0, 2)) {
      const fetched = await fetchHtmlWithTimeout(sc.url, 4500);
      if (!fetched) continue;
      const parsed = extractArticleFromParsedHtml(fetched.html, fetched.finalUrl);
      if (!parsed?.supplements?.length) continue;
      if (!bestArticle) {
        bestArticle = parsed;
      } else {
        const seen = new Set((bestArticle.supplements || []).map((s) => normalizeUrlKey(s.url)));
        if (bestArticle.mainPdfUrl) seen.add(normalizeUrlKey(bestArticle.mainPdfUrl));
        for (const s of parsed.supplements) {
          const k = normalizeUrlKey(s.url);
          if (!seen.has(k) && bestArticle.supplements.length < 20) {
            seen.add(k);
            bestArticle.supplements.push(s);
          }
        }
      }
    }
  } else if (bestArticle) {
    bestArticle = await enrichBiorxivSupplements(bestArticle);
  }

  if (bestArticle) {
    return {
      article: bestArticle,
      tabId: null,
      sourceLabel: 'companion article page',
    };
  }
  return null;
}

function mergePdfTabWithCompanion(pdfScraped, companionRes) {
  const art = companionRes.article;
  const pdfUrl = pdfScraped.mainPdfUrl || pdfScraped.pageUrl || '';
  const pdfKey = normalizeUrlKey(pdfUrl);

  const SUPP_FILE_RE =
    /(?:^|[_\-\s/.])(?:supp(?:lement(?:al|ary)?)?|moesm\d*|mmc\d+|document[_\-\s]?s\d+|table[_\-\s]?s\d+|fig(?:ure)?[_\-\s]?s\d+|si[_\-\s]?appendix|additional[_\-\s]?file|esm|sm\.pdf|media-\d+)(?:$|[_\-\s/.?#])/i;

  // Detect whether the user opened a SUPPLEMENTARY PDF tab directly (vs the Main PDF tab)
  const matchedSupp = (art.supplements || []).find((s) => normalizeUrlKey(s.url) === pdfKey);
  let fname = '';
  try {
    fname = decodeURIComponent(new URL(pdfUrl).pathname.split('/').pop() || '');
  } catch {
    fname = '';
  }
  const looksLikeSuppPdf =
    Boolean(matchedSupp) ||
    (Boolean(art.mainPdfUrl) &&
      normalizeUrlKey(art.mainPdfUrl) !== pdfKey &&
      SUPP_FILE_RE.test(fname || pdfUrl));

  const mergedSupps = [];
  const seenKeys = new Set();

  if (looksLikeSuppPdf) {
    // Current tab itself IS a supplementary PDF — attach it as a supplement, never overwrite Main PDF!
    seenKeys.add(pdfKey);
    mergedSupps.push({
      url: pdfUrl,
      label: matchedSupp?.label || fname || 'Current Supplementary PDF tab',
      kind: matchedSupp?.kind || 'supp',
      defaultChecked: true,
      isCurrentTab: true,
    });
    for (const s of art.supplements || []) {
      const k = normalizeUrlKey(s.url);
      if (!seenKeys.has(k) && mergedSupps.length < 20) {
        seenKeys.add(k);
        mergedSupps.push({ ...s, defaultChecked: false });
      }
    }
  } else {
    // Current tab IS the Main PDF — pull all companion supplements alongside it!
    seenKeys.add(pdfKey);
    for (const s of art.supplements || []) {
      const k = normalizeUrlKey(s.url);
      if (!seenKeys.has(k) && mergedSupps.length < 20) {
        seenKeys.add(k);
        mergedSupps.push({ ...s });
      }
    }
  }

  return {
    ...pdfScraped,
    pageUrl: art.pageUrl || pdfScraped.pageUrl,
    title: art.title || pdfScraped.title,
    doi: art.doi || pdfScraped.doi,
    journal: art.journal || pdfScraped.journal,
    year: art.year || pdfScraped.year,
    authors: art.authors || pdfScraped.authors,
    authors_list: (art.authors_list && art.authors_list.length > 0) ? art.authors_list : (pdfScraped.authors_list || []),
    abstract: art.abstract || pdfScraped.abstract || '',
    pmid: art.pmid || pdfScraped.pmid || '',
    volume: art.volume || pdfScraped.volume || '',
    issue: art.issue || pdfScraped.issue || '',
    pages: art.pages || pdfScraped.pages || '',
    mainPdfUrl: looksLikeSuppPdf ? '' : pdfUrl,
    mainPdfLabel: looksLikeSuppPdf ? '' : (pdfScraped.mainPdfLabel || 'Current PDF tab'),
    supplements: mergedSupps,
    extendedDataCount: art.extendedDataCount || 0,
    isCurrentTabSupplement: looksLikeSuppPdf,
    companionSourceLabel: companionRes.sourceLabel,
  };
}

/** Executed inside the active web page via chrome.scripting.executeScript */
function scrapeActivePage() {
  const getMeta = (names) => {
    for (const n of names) {
      const el =
        document.querySelector(`meta[name="${n}" i]`) ||
        document.querySelector(`meta[property="${n}" i]`);
      if (el && el.content && el.content.trim()) return el.content.trim();
    }
    return '';
  };

  const getMetaAll = (names) => {
    const vals = [];
    for (const n of names) {
      document.querySelectorAll(`meta[name="${n}" i]`).forEach((el) => {
        if (el.content && el.content.trim()) vals.push(el.content.trim());
      });
    }
    return vals;
  };

  const pageUrl = window.location.href;
  const isDirectPdf =
    document.contentType === 'application/pdf' ||
    /\.pdf(?:[?#].*)?$/i.test(pageUrl) ||
    Boolean(document.querySelector('embed[type="application/pdf"]'));

  let title = getMeta(['citation_title', 'dc.title', 'og:title', 'twitter:title']);
  let doi = getMeta(['citation_doi', 'dc.identifier', 'prism.doi', 'bepress_citation_doi']);
  let journal = getMeta(['citation_journal_title', 'prism.publicationName', 'dc.source']);
  let dateStr = getMeta(['citation_publication_date', 'citation_date', 'dc.date', 'prism.publicationDate']);
  let abstractText = getMeta(['citation_abstract', 'dc.description', 'description', 'og:description']);
  let authorsList = getMetaAll(['citation_author', 'dc.creator']);
  let pmid = getMeta(['citation_pmid']);
  let volume = getMeta(['citation_volume', 'prism.volume']);
  let issue = getMeta(['citation_issue', 'prism.number']);
  const firstPage = getMeta(['citation_firstpage', 'prism.startingPage']);
  const lastPage = getMeta(['citation_lastpage', 'prism.endingPage']);
  let pages = firstPage && lastPage ? `${firstPage}–${lastPage}` : firstPage;

  // Check JSON-LD ScholarlyArticle if present
  try {
    const ldScripts = document.querySelectorAll('script[type="application/ld+json"]');
    for (const sc of ldScripts) {
      const parsed = JSON.parse(sc.textContent || '{}');
      const items = Array.isArray(parsed) ? parsed : [parsed];
      for (const it of items) {
        if (!it || typeof it !== 'object') continue;
        if (!title && it.headline) title = String(it.headline);
        if (!title && it.name) title = String(it.name);
        if (!doi && it.identifier && String(it.identifier).includes('10.')) {
          doi = String(it.identifier);
        }
        if (!doi && it.sameAs && String(it.sameAs).includes('doi.org/10.')) {
          doi = String(it.sameAs);
        }
        if (authorsList.length === 0 && Array.isArray(it.author)) {
          authorsList = it.author
            .map((a) => (typeof a === 'string' ? a : a?.name || ''))
            .filter(Boolean);
        }
      }
    }
  } catch {
    // ignore malformed JSON-LD
  }

  // Clean DOI
  const doiMatch = (doi || '').match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
  if (doiMatch) {
    doi = doiMatch[0].replace(/[.,;)\]]+$/, '');
  } else {
    // Check URL or visible DOI links on page
    const urlDoi = pageUrl.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
    if (urlDoi) {
      doi = urlDoi[0].replace(/[.,;)\]]+$/, '');
    } else {
      const doiLink = document.querySelector('a[href*="doi.org/10."]');
      const lm = doiLink?.getAttribute('href')?.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
      if (lm) doi = lm[0].replace(/[.,;)\]]+$/, '');
      else doi = '';
    }
  }

  const yrMatch = (dateStr || '').match(/\b(19\d{2}|20\d{2})\b/);
  const year = yrMatch ? parseInt(yrMatch[1], 10) : null;

  if (!title && !isDirectPdf) {
    const h1 = document.querySelector('h1');
    title = (h1?.textContent || document.title || '').replace(/\s+/g, ' ').trim();
  }
  if (!title && isDirectPdf) {
    try {
      const seg = decodeURIComponent(new URL(pageUrl).pathname.split('/').pop() || '');
      title = seg.replace(/\.pdf$/i, '').replace(/[_-]+/g, ' ').trim();
    } catch {
      title = document.title || 'PDF Document';
    }
  }

  // DOM fallback for publishers that omit <meta name="citation_author"> (e.g. ScienceDirect / Cell Press)
  if (authorsList.length === 0 && !isDirectPdf) {
    const seenAuth = new Set();
    const sdAuthors = document.querySelectorAll(
      '.author-group a.author, .author-group .author, .author-group button.author, [data-testid="author"]'
    );
    sdAuthors.forEach((el) => {
      const given = (el.querySelector('.given-name')?.textContent || '').replace(/\s+/g, ' ').trim();
      const sur = (el.querySelector('.surname')?.textContent || '').replace(/\s+/g, ' ').trim();
      let full = '';
      if (given || sur) {
        full = `${given} ${sur}`.trim();
      } else {
        // Clone and strip superscript affiliation/note markers
        const clone = el.cloneNode(true);
        clone.querySelectorAll('sup, svg, .icon, [aria-hidden="true"]').forEach((n) => n.remove());
        full = (clone.textContent || '').replace(/\s+/g, ' ').trim();
      }
      full = full.replace(/[,;*†‡§]+$/g, '').trim();
      if (full && full.length >= 2 && full.length <= 80 && !seenAuth.has(full.toLowerCase())) {
        seenAuth.add(full.toLowerCase());
        authorsList.push(full);
      }
    });
  }

  // Normalize authors (handle "Last, First" -> "First Last")
  authorsList = authorsList
    .map((a) => {
      const s = a.replace(/\s+/g, ' ').trim();
      if (s.includes(',')) {
        const [last, first] = s.split(',', 2).map((x) => x.trim());
        if (last && first) return `${first} ${last}`;
      }
      return s;
    })
    .filter(Boolean);

  const authors =
    authorsList.length <= 4
      ? authorsList.join(', ')
      : `${authorsList.slice(0, 3).join(', ')}, … ${authorsList[authorsList.length - 1]}`;

  // Helper to resolve relative URLs safely
  const absUrl = (u) => {
    if (!u) return '';
    try {
      return new URL(u, pageUrl).href;
    } catch {
      return '';
    }
  };

  // Detect Main PDF URL
  let mainPdfUrl = '';
  let mainPdfLabel = '';
  if (isDirectPdf) {
    mainPdfUrl = pageUrl;
    mainPdfLabel = decodeURIComponent(new URL(pageUrl).pathname.split('/').pop() || 'article.pdf');
  } else {
    let metaPdf = absUrl(getMeta(['citation_pdf_url', 'bepress_citation_pdf_url']));
    // Science / Atypon / Wiley often put an interactive HTML reader (`/doi/epdf/...`) in citation_pdf_url;
    // prefer the direct binary `/doi/pdf/...` URL instead!
    if (metaPdf && /\/doi\/epdf\//i.test(metaPdf)) {
      metaPdf = metaPdf.replace(/\/doi\/epdf\//i, '/doi/pdf/');
    }
    if (metaPdf) {
      mainPdfUrl = metaPdf;
      mainPdfLabel = 'Published article PDF';
    }
  }

  // Scan page links for main PDF (if missing), supplementary PDFs, other PDFs, AND Nature Extended Data HTML figures
  const suppCandidates = [];
  const seenSupps = new Set();

  // Detect Nature / Springer Extended Data HTML figures (which are embedded inside Nature's main PDF!)
  const extendedDataItems = [];
  const seenEd = new Set();
  if (!isDirectPdf) {
    document.querySelectorAll('a[href*="/figures/"]').forEach((a) => {
      const txt = (a.textContent || '').replace(/\s+/g, ' ').trim();
      const hasEdImg = Boolean(a.getAttribute('data-supp-info-image'));
      if (/^Extended\s+Data\s+Fig/i.test(txt) || (hasEdImg && /extended\s+data/i.test(txt))) {
        const href = absUrl(a.getAttribute('href') || '');
        if (href && !seenEd.has(href)) {
          seenEd.add(href);
          extendedDataItems.push({ url: href, label: txt.slice(0, 72) });
        }
      }
    });
  }

  const SUPP_RE =
    /(?:^|[_\-\s/.])(?:supp(?:lement(?:al|ary)?)?|extended\s+data|supporting\s+info(?:rmation)?|moesm\d*|mmc\d+|document\s*s\d+|table\s*s\d+|figure\s*s\d+|fig\s*s\d+|si\s*appendix|additional\s+file|appendix|esm|sm\.pdf)(?:$|[_\-\s/.?#])/i;
  const OTHER_NON_FIG_RE =
    /\b(?:reporting\s+summary|peer\s+review|editorial\s+policy|checklist|transparency|conflict\s+of\s+interest|author\s+checklist)\b/i;
  const COMBINED_RE =
    /\b(?:article\s+plus\s+supp(?:lement(?:al|ary)?)?|merged\s+pdf|combined\s+(?:article|pdf)|main\s+(?:text|article)\s*(?:\+|and)\s*supp)/i;
  const GENERIC_LINK_RE =
    /^(?:download(?:\s*:\s*download)?\s*(?:acrobat\s*)?pdf(?:\s*file)?|view\s*pdf|download\s*pdf|full\s*text\s*pdf|article\s*pdf|get\s*pdf|open\s*pdf|pdf)(?:\s*\([^)]*\))?$/i;

  // Current article identifiers so we NEVER scrape "View PDF" links for Recommended / Cited / Referenced articles!
  const pagePiiMatch = pageUrl.match(/\/(?:pii|article)\/(S[A-Z0-9-]{8,})/i);
  const pagePii = pagePiiMatch ? pagePiiMatch[1].replace(/-/g, '').toUpperCase() : '';
  const pageNatureIdMatch = pageUrl.match(/\/articles\/([a-z0-9-]+)(?:[/?#]|$)/i);
  const pageNatureId = pageNatureIdMatch ? pageNatureIdMatch[1].toLowerCase() : '';
  const normPageDoi = (doi || '').toLowerCase();

  const FOREIGN_SECTION_SEL = [
    '#recommended-articles',
    '#citing-articles',
    '#references',
    '#bibliography',
    '.RecommendedArticles',
    '.RelatedArticles',
    '.CitingArticles',
    '.References',
    '.references',
    '.reference',
    '.bib-reference',
    '.bibliography',
    '.ref-list',
    '[id*="recommend" i]',
    '[class*="recommend" i]',
    '[id*="related-article" i]',
    '[class*="related-article" i]',
    '[id*="citing" i]',
    '[class*="citing-article" i]',
    '[class*="reference-list" i]',
    '[class*="References" i]',
    'section[aria-label*="Reference" i]',
    'section[aria-label*="Recommend" i]',
    'section[aria-label*="Citing" i]',
  ].join(', ');

  const isForeignArticleLink = (a, href) => {
    // 1. Cross-article ScienceDirect / Cell Press PII mismatch (eliminates all Recommended & Referenced "View PDF" links!)
    if (pagePii) {
      const mPii = href.match(/\/(?:pii|article)\/(S[A-Z0-9-]{8,})/i);
      if (mPii) {
        const linkPii = mPii[1].replace(/-/g, '').toUpperCase();
        if (linkPii && linkPii !== pagePii) return true;
      }
      const mEis = href.match(/\b(S\d{15,17}[X\d]?)\b/i);
      if (mEis && mEis[1].toUpperCase() !== pagePii) return true;
    }
    // 2. Cross-article Nature / Springer slug mismatch
    if (pageNatureId) {
      const mNat = href.match(/\/articles\/([a-z0-9-]+?)(?:\.pdf|[/?#]|$)/i);
      if (mNat && mNat[1].toLowerCase() !== pageNatureId) return true;
    }
    // 3. Cross-article DOI mismatch inside href
    if (normPageDoi) {
      const mDoi = href.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i);
      if (mDoi) {
        const linkDoi = mDoi[0].replace(/[.,;)\]]+$/, '').toLowerCase();
        if (linkDoi !== normPageDoi && !linkDoi.startsWith(normPageDoi) && !normPageDoi.startsWith(linkDoi)) {
          return true;
        }
      }
    }
    // 4. Inside a Recommended / Related / Citing / References DOM container
    if (a.closest(FOREIGN_SECTION_SEL)) return true;
    // 5. Inside a sidebar <aside> unless it explicitly carries THIS article's PII or supplement marker
    const aside = a.closest('aside');
    if (aside) {
      const asideText = (aside.textContent || '').slice(0, 120).toLowerCase();
      if (/recommend|related|citing|most\s+cited|similar\s+articles/.test(asideText)) {
        return true;
      }
    }
    return false;
  };

  /**
   * When an anchor's own text is generic (e.g. ScienceDirect's "Download: Download Acrobat PDF file (59MB)"),
   * read the real caption/description from its enclosing supplement item (e.g. "Document S1. Figures S1–S7.").
   */
  const extractRichLabel = (a, rawText, href) => {
    const cleanRaw = rawText.replace(/\(\s*download\s*pdf\s*\)/gi, '').replace(/\s+/g, ' ').trim();
    const sizeMatch = cleanRaw.match(/\(\s*\d+(?:\.\d+)?\s*[KMG]B\s*\)/i);
    const sizeSuffix = sizeMatch ? ` ${sizeMatch[0].replace(/\s+/g, '')}` : '';

    const isGeneric = !cleanRaw || GENERIC_LINK_RE.test(cleanRaw);
    if (!isGeneric) {
      return cleanRaw;
    }

    // 1. Check immediate next sibling of `a` (or its 1-link wrapper) — handles ScienceDirect's
    //    flat `<div class="download-link"><a>Download...</a></div><div class="captions"><p>Document S1...</p></div>` layout!
    let candidateDesc = '';
    const siblingAnchors = [a];
    if (a.parentElement && a.parentElement !== document.body) {
      const pLinks = a.parentElement.querySelectorAll('a[href]');
      if (pLinks.length === 1) siblingAnchors.push(a.parentElement);
    }
    for (const el of siblingAnchors) {
      const nextEl = el.nextElementSibling;
      if (!nextEl) continue;
      if (nextEl.querySelector('a[href*=".pdf" i], a[href*="pdfft" i]')) continue;
      const nextTxt = (nextEl.textContent || '')
        .replace(/download\s*:\s*download\s*(?:acrobat\s*)?pdf(?:\s*file)?(?:\s*\([^)]*\))?/gi, '')
        .replace(/\s+/g, ' ')
        .trim();
      if (nextTxt && nextTxt.length >= 4 && nextTxt.length <= 220 && !GENERIC_LINK_RE.test(nextTxt)) {
        candidateDesc = nextTxt;
        break;
      }
    }

    // 2. Otherwise walk up 1..2 ancestors to find the tight supplement row/card containing ONLY this link
    if (!candidateDesc) {
      const itemBox =
        a.closest(
          '.download-link-wrapper, .attachment, .appendix-item, .supplementary-material, .supp-item, [class*="supplement" i], [class*="appendix" i], li, tr, dd, figure'
        ) || a.parentElement;

      const searchBoxes = [];
      if (itemBox) searchBoxes.push(itemBox);
      if (itemBox?.parentElement && itemBox.parentElement !== document.body) {
        searchBoxes.push(itemBox.parentElement);
      }

      for (const box of searchBoxes) {
        // Only trust a container that holds a single PDF download link (never grab a whole section!)
        const pdfLinksInBox = Array.from(box.querySelectorAll('a[href]')).filter((el) =>
          /\.pdf(?:[?#]|$)|\/pdfft|mmc\d+|download/i.test(
            `${el.getAttribute('href') || ''} ${el.textContent || ''}`
          )
        );
        if (pdfLinksInBox.length > 1) continue;

        // Prefer explicit caption/description child elements (ScienceDirect uses .captions / p)
        const capEl = box.querySelector('.captions, .caption, .description, figcaption, p');
        if (capEl && !capEl.contains(a)) {
          const capTxt = (capEl.textContent || '').replace(/\s+/g, ' ').trim();
          if (capTxt && !GENERIC_LINK_RE.test(capTxt)) {
            candidateDesc = capTxt;
            break;
          }
        }

        // Otherwise take sibling text inside the same tight wrapper (excluding the anchor itself)
        const clone = box.cloneNode(true);
        clone.querySelectorAll('a, button, svg').forEach((n) => n.remove());
        const sibTxt = (clone.textContent || '')
          .replace(/download\s*:\s*download\s*(?:acrobat\s*)?pdf(?:\s*file)?(?:\s*\([^)]*\))?/gi, '')
          .replace(/\s+/g, ' ')
          .trim();
        if (sibTxt && sibTxt.length >= 4 && sibTxt.length <= 180 && !GENERIC_LINK_RE.test(sibTxt)) {
          candidateDesc = sibTxt;
          break;
        }
      }
    }

    if (candidateDesc) {
      const trimmed = candidateDesc.length > 82 ? `${candidateDesc.slice(0, 79).trim()}…` : candidateDesc;
      return `${trimmed}${sizeSuffix}`;
    }

    let fname = '';
    try {
      fname = decodeURIComponent(new URL(href).pathname.split('/').pop() || '');
    } catch {
      fname = '';
    }
    if (fname && /\.pdf$/i.test(fname)) {
      return `${fname}${sizeSuffix}`;
    }
    return cleanRaw || 'Supplementary PDF';
  };

  if (!isDirectPdf) {
    const anchors = Array.from(document.querySelectorAll('a[href]'));
    for (const a of anchors) {
      const href = absUrl(a.getAttribute('href') || '');
      if (!href || !href.startsWith('http')) continue;
      if (isForeignArticleLink(a, href)) continue;

      const text = (a.textContent || a.getAttribute('aria-label') || a.getAttribute('title') || '')
        .replace(/\s+/g, ' ')
        .trim();
      const lowHref = href.toLowerCase();
      const lowText = text.toLowerCase();
      // Skip non-PDF supplementary data files (CSV/XLSX/ZIP/MP4/DOCX)
      if (/\.(?:csv|xlsx?|tsv|zip|gz|tar|mp4|mov|avi|docx?|pptx?|txt|xml)(?:[?#]|$)/i.test(lowHref)) {
        continue;
      }
      const looksPdf =
        /\.pdf(?:[?#]|$)/i.test(lowHref) ||
        lowHref.includes('/pdf/') ||
        lowHref.includes('/pdfft') ||
        lowHref.includes('pdfdirect') ||
        lowHref.includes('download=true') ||
        /\bpdf\b/i.test(lowText);

      if (!looksPdf) continue;

      const richLabel = extractRichLabel(a, text, href);
      const lowRich = richLabel.toLowerCase();
      const isCombined = COMBINED_RE.test(lowRich) || COMBINED_RE.test(lowText);
      const isOtherDoc = OTHER_NON_FIG_RE.test(lowRich) || OTHER_NON_FIG_RE.test(lowText) || OTHER_NON_FIG_RE.test(lowHref);
      const isSupp =
        SUPP_RE.test(lowRich) || SUPP_RE.test(lowText) || SUPP_RE.test(lowHref) || isOtherDoc || isCombined;

      // Normalize interactive ePDF reader links (e.g. Science / Wiley `/doi/epdf/...`) to direct binary PDFs
      const normalizedHref = /\/doi\/epdf\//i.test(href) ? href.replace(/\/doi\/epdf\//i, '/doi/pdf/') : href;
      const lowNormHref = normalizedHref.toLowerCase();

      if (!mainPdfUrl && !isSupp) {
        const strongMain =
          /download\s*pdf|full\s*text\s*pdf|view\s*pdf|article\s*pdf|\bpdf\b/i.test(lowText) ||
          /\.full\.pdf(?:[?#]|$)|\/pdfft|\/pdfdirect\/|\/doi\/pdf\//i.test(lowNormHref);
        if (strongMain) {
          mainPdfUrl = normalizedHref;
          mainPdfLabel =
            !text || GENERIC_LINK_RE.test(text)
              ? 'Article PDF'
              : text.length <= 48
              ? text
              : 'Article PDF';
          continue;
        }
      }

      // Normalize dedupe key (ignore trivial hash / download=true duplicates of main PDF)
      const dedupeKey = normalizedHref.split('#')[0].split('?')[0];
      const mainKey = mainPdfUrl ? mainPdfUrl.split('#')[0].split('?')[0] : '';
      if (dedupeKey !== mainKey && !seenSupps.has(dedupeKey) && suppCandidates.length < 20) {
        seenSupps.add(dedupeKey);
        suppCandidates.push({
          url: normalizedHref,
          label: richLabel.slice(0, 96),
          kind: isCombined ? 'combo' : isOtherDoc ? 'other' : 'supp',
          defaultChecked: !isOtherDoc && !isCombined && isSupp,
        });
      }
    }

    // If a combined "Article plus supplemental" PDF exists and there is NO separate main PDF or pure supplement, check it by default
    if (suppCandidates.length > 0 && !suppCandidates.some((s) => s.defaultChecked)) {
      const combo = suppCandidates.find((s) => s.kind === 'combo');
      if (combo && !mainPdfUrl) combo.defaultChecked = true;
    }
  }

  return {
    pageUrl,
    isDirectPdf,
    title,
    doi,
    journal,
    year,
    authors,
    authors_list: authorsList,
    abstract: abstractText.slice(0, 4000),
    pmid,
    volume,
    issue,
    pages,
    mainPdfUrl,
    mainPdfLabel,
    supplements: suppCandidates,
    extendedDataCount: extendedDataItems.length,
  };
}

/**
 * Fetch a PDF URL inside the active (or companion) tab's authenticated context (same cookies +
 * same-origin Referer), following 1-hop HTML PDF redirect stubs when present, returning base64
 * bytes if the response begins with `%PDF-`.
 */
async function fetchPdfInPageContext(url) {
  const tryFetch = async (targetUrl, allowHop) => {
    const resp = await fetch(targetUrl, { credentials: 'include' });
    if (!resp.ok) return { ok: false, reason: `HTTP ${resp.status}` };
    const buf = await resp.arrayBuffer();
    const bytes = new Uint8Array(buf);
    if (bytes.length < 256) return { ok: false, reason: 'File too small' };
    // Verify %PDF- magic header within first 1024 bytes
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
      return { ok: false, reason: 'Publisher returned HTML / login page instead of PDF' };
    }
    if (bytes.length < 1000) return { ok: false, reason: 'File too small' };
    // Convert to base64 in chunks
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

function extractHtmlPdfRedirectUrl(htmlText, baseUrl) {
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

/** Fallback fetch directly from the extension context (handles cross-origin publisher CDNs!). */
async function fetchPdfInExtensionContext(url, allowHop = true) {
  try {
    const resp = await fetch(url, { credentials: 'include' });
    if (!resp.ok) return { ok: false, reason: `HTTP ${resp.status}` };
    const buf = await resp.arrayBuffer();
    const bytes = new Uint8Array(buf);
    if (bytes.length < 256) return { ok: false, reason: 'File too small' };
    const head = String.fromCharCode(...bytes.slice(0, Math.min(1024, bytes.length)));
    if (!head.includes('%PDF-')) {
      if (allowHop && bytes.length < 350000) {
        const html = new TextDecoder('utf-8', { fatal: false }).decode(bytes);
        const nextUrl = extractHtmlPdfRedirectUrl(html, resp.url || url);
        if (nextUrl) {
          return fetchPdfInExtensionContext(nextUrl, false);
        }
      }
      return { ok: false, reason: 'Publisher returned HTML or verification page instead of PDF' };
    }
    if (bytes.length < 1000) return { ok: false, reason: 'File too small' };
    let filename = '';
    const cd = resp.headers.get('content-disposition') || '';
    const fnMatch = cd.match(/filename\*?=(?:UTF-8'')?["']?([^"';\r\n]+)/i);
    if (fnMatch) filename = decodeURIComponent(fnMatch[1].trim());
    if (!filename) {
      try {
        filename = decodeURIComponent(new URL(resp.url || url).pathname.split('/').pop() || '');
      } catch {
        filename = '';
      }
    }
    if (!filename || !filename.toLowerCase().endsWith('.pdf')) {
      filename = `${filename || 'paper'}.pdf`;
    }
    return { ok: true, blob: new Blob([bytes], { type: 'application/pdf' }), filename };
  } catch (err) {
    return { ok: false, reason: String(err) };
  }
}

function base64ToPdfBlob(b64) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return new Blob([bytes], { type: 'application/pdf' });
}

async function fetchAuthenticatedPdf(url, preferredTabId = null) {
  // Try extension-level fetch first (supports cross-origin publisher CDNs with full cookies!)
  const extRes = await fetchPdfInExtensionContext(url);
  if (extRes.ok) return extRes;

  // Fallback: try inside preferred/companion tab and/or active tab (preserves strict same-origin Referer)
  const tabCandidates = [];
  if (preferredTabId) tabCandidates.push(preferredTabId);
  if (activeTab?.id && activeTab.id !== preferredTabId) tabCandidates.push(activeTab.id);

  for (const tid of tabCandidates) {
    try {
      const [{ result }] = await chrome.scripting.executeScript({
        target: { tabId: tid },
        func: fetchPdfInPageContext,
        args: [url],
      });
      if (result && result.ok && result.base64) {
        return {
          ok: true,
          blob: base64ToPdfBlob(result.base64),
          filename: result.filename,
        };
      }
    } catch {
      // ignore script injection restriction on chrome:// or PDF viewer tabs
    }
  }
  return extRes;
}

function normalizeSupplementFilename(raw) {
  if (!raw) return '';
  let name = String(raw).trim();
  try {
    if (/^https?:\/\//i.test(name)) {
      name = decodeURIComponent(new URL(name).pathname.split('/').pop() || '');
    }
  } catch {
    // keep raw string
  }
  return name
    .replace(/\.pdf$/i, '')
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '');
}

function renderDetectedFiles() {
  const mainRow = $('mainPdfRow');
  const suppList = $('suppList');
  const noHint = $('noPdfHint');
  mainRow.innerHTML = '';
  suppList.innerHTML = '';

  const hasMain = Boolean(scraped?.mainPdfUrl);
  const supps = scraped?.supplements || [];
  const edCount = scraped?.extendedDataCount || 0;
  const existingSuppNames = new Set(
    singleExistingSupplements
      .map((es) => normalizeSupplementFilename(es?.filename))
      .filter((n) => n.length >= 3)
  );

  if (hasMain) {
    const alreadyHasMain = Boolean(singleExistingPaper?.has_pdf);
    mainRow.innerHTML = `
      <label class="file-item" title="${scraped.mainPdfUrl}">
        <input id="chkMainPdf" type="checkbox" ${alreadyHasMain ? '' : 'checked'} />
        <span class="file-badge main">Main</span>
        <span class="file-name">${scraped.mainPdfLabel || 'Article PDF'}</span>
        ${alreadyHasMain ? '<span class="file-already-note">✓ Saved</span>' : ''}
      </label>
    `;
  }

  if (edCount > 0) {
    const edNote = document.createElement('div');
    edNote.className = 'ed-info-note';
    edNote.textContent = hasMain
      ? `✓ ${edCount} Extended Data Figure${edCount > 1 ? 's' : ''} detected (embedded inside the main Nature PDF)`
      : `ℹ ${edCount} Extended Data Figure${edCount > 1 ? 's' : ''} listed on this page (embedded in Nature's full PDF)`;
    suppList.appendChild(edNote);
  }

  supps.forEach((s, idx) => {
    const lbl = document.createElement('label');
    lbl.className = 'file-item';
    lbl.title = `${s.label}\n${s.url}`;
    const isOther = s.kind === 'other';
    const isCombo = s.kind === 'combo';
    const badgeCls = isCombo ? 'combo' : isOther ? 'other' : 'supp';
    const badgeTxt = isCombo ? 'Full+Supp' : isOther ? 'Other' : 'Supp';
    const candUrlNorm = normalizeSupplementFilename(s.url);
    const candLabelNorm = normalizeSupplementFilename(s.label);
    const alreadyLinked =
      (candUrlNorm.length >= 3 && existingSuppNames.has(candUrlNorm)) ||
      (candLabelNorm.length >= 3 && existingSuppNames.has(candLabelNorm));
    const checkedAttr = !alreadyLinked && s.defaultChecked !== false ? 'checked' : '';
    lbl.innerHTML = `
      <input type="checkbox" class="chk-supp" data-idx="${idx}" ${checkedAttr} />
      <span class="file-badge ${badgeCls}">${badgeTxt}</span>
      <span class="file-name"></span>
      ${alreadyLinked ? '<span class="file-already-note">(already linked)</span>' : ''}
    `;
    lbl.querySelector('.file-name').textContent = s.label;
    suppList.appendChild(lbl);
  });

  if (!hasMain && supps.length === 0) {
    noHint.classList.remove('hidden');
  } else {
    noHint.classList.add('hidden');
  }
}

async function checkIterLitConnection() {
  const connEl = $('connStatus');
  const blockedEl = $('blockedBanner');
  const queueEl = $('queueBanner');
  const existingEl = $('existingBanner');
  const saveBtn = $('saveBtn');

  connEl.className = 'clip-conn checking';
  connEl.textContent = 'Connecting to IterLit…';
  blockedEl.classList.add('hidden');
  queueEl.classList.add('hidden');
  existingEl.classList.add('hidden');
  serverReady = false;
  clipperDisabledBySettings = false;
  singleExistingPaper = null;
  singleExistingSupplements = [];
  saveBtn.disabled = true;
  saveBtn.textContent = 'Save to IterLit';

  try {
    const qs = new URLSearchParams();
    if (scraped?.doi) qs.set('doi', scraped.doi);
    if (scraped?.title) qs.set('title', scraped.title);
    const resp = await fetch(`${serverUrl}/api/clipper/status?${qs.toString()}`);
    if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
    const data = await resp.json();

    if (!data.enabled) {
      clipperDisabledBySettings = true;
      connEl.className = 'clip-conn err';
      connEl.textContent = 'Disabled in IterLit Settings';
      blockedEl.textContent =
        'Browser Extension integration is turned off in IterLit. Open IterLit → Library → Settings to enable it.';
      blockedEl.classList.remove('hidden');
      return;
    }

    serverReady = true;
    connEl.className = 'clip-conn ok';
    connEl.textContent = `Connected (${serverUrl.replace(/^https?:\/\//, '')})`;
    saveBtn.disabled = false;
    saveBtn.textContent = 'Save to IterLit';

    // Auto-flush any offline clips queued while IterLit was closed!
    try {
      const qCountRes = await chrome.runtime.sendMessage({ type: 'LITREADER_QUEUE_COUNT' });
      if (qCountRes?.count > 0) {
        queueEl.textContent = `Syncing ${qCountRes.count} queued offline paper(s) into IterLit…`;
        queueEl.classList.remove('hidden');
        const flushRes = await chrome.runtime.sendMessage({ type: 'LITREADER_QUEUE_FLUSH' });
        if (flushRes?.synced > 0) {
          queueEl.textContent = `Synced ${flushRes.synced} queued paper(s) into your IterLit library!`;
        } else if (flushRes?.remaining === 0) {
          queueEl.classList.add('hidden');
        }
      }
    } catch {
      // ignore if service worker waking up
    }

    // Populate collections dropdowns (both Single Tab and All Open Tabs)
    for (const selId of ['collectionSelect', 'batchCollectionSelect']) {
      const sel = $(selId);
      if (!sel) continue;
      const prevVal = sel.value;
      sel.innerHTML = '<option value="">None (All Papers)</option>';
      for (const c of data.collections || []) {
        const opt = document.createElement('option');
        opt.value = c.id;
        opt.textContent = c.name;
        sel.appendChild(opt);
      }
      if (prevVal) sel.value = prevVal;
    }

    singleExistingPaper = data.existing_paper || null;
    singleExistingSupplements = Array.isArray(data.existing_supplements)
      ? data.existing_supplements
      : [];
    if (singleExistingPaper) {
      const ep = singleExistingPaper;
      const suppCount = Math.max(
        singleExistingSupplements.length,
        typeof data.supplement_count === 'number' ? data.supplement_count : 0,
        Array.isArray(ep.supplement_ids) ? ep.supplement_ids.length : 0
      );
      const suppSuffix =
        suppCount > 0 ? ` · ${suppCount} supplement${suppCount > 1 ? 's' : ''} already linked` : '';
      existingEl.innerHTML = '';
      if (ep.has_pdf) {
        existingEl.className = 'banner status-downloaded';
        const strong = document.createElement('strong');
        strong.textContent = `✓ Already downloaded in IterLit${suppSuffix}`;
        const sub = document.createElement('span');
        sub.textContent = `You already have "${ep.title.slice(0, 62)}${ep.title.length > 62 ? '…' : ''}". Main PDF is unchecked—only save if adding new supplements, tags, or a collection.`;
        existingEl.appendChild(strong);
        existingEl.appendChild(sub);
      } else {
        existingEl.className = 'banner status-needs-pdf';
        const strong = document.createElement('strong');
        strong.textContent = `↓ In your Library — Missing PDF${suppSuffix}`;
        const sub = document.createElement('span');
        sub.textContent = `Ready to attach this PDF directly to "${ep.title.slice(0, 62)}${ep.title.length > 62 ? '…' : ''}".`;
        existingEl.appendChild(strong);
        existingEl.appendChild(sub);
      }
      if (currentMode === 'single') existingEl.classList.remove('hidden');
      renderDetectedFiles();
      // Stamp live badge on this tab (and its companion tab if any!) immediately
      try {
        const badgeTabs = [activeTab?.id, companionTabId].filter(Boolean);
        if (badgeTabs.length > 0) {
          void chrome.runtime.sendMessage({
            type: 'LITREADER_SET_TAB_BADGE',
            tabIds: badgeTabs,
            status: ep.has_pdf ? 'downloaded' : 'needs_pdf',
            title: ep.title || scraped?.title || '',
          });
        }
      } catch {
        // ignore
      }
    } else {
      existingEl.className = 'banner info hidden';
      existingEl.textContent = '';
      renderDetectedFiles();
      try {
        if (activeTab?.id) {
          void chrome.runtime.sendMessage({
            type: 'LITREADER_SET_TAB_BADGE',
            tabIds: [activeTab.id],
            status: 'none',
          });
        }
      } catch {
        // ignore
      }
    }
  } catch {
    connEl.className = 'clip-conn err';
    connEl.textContent = 'Offline mode (IterLit closed)';
    let pendingCount = 0;
    try {
      const qc = await chrome.runtime.sendMessage({ type: 'LITREADER_QUEUE_COUNT' });
      pendingCount = qc?.count || 0;
    } catch {
      // ignore
    }
    queueEl.textContent =
      (pendingCount > 0 ? `${pendingCount} paper(s) queued. ` : '') +
      'IterLit is not running right now — you can queue this paper now and it will auto-import as soon as IterLit starts (or enable Background Tray in IterLit Settings so clips always import immediately).';
    queueEl.classList.remove('hidden');
    saveBtn.disabled = false;
    saveBtn.textContent = 'Queue for IterLit';
  }
  syncSaveButtonState();
}

function syncSaveButtonState() {
  const saveBtn = $('saveBtn');
  if (!saveBtn) return;
  if (clipperDisabledBySettings) {
    saveBtn.disabled = true;
    saveBtn.textContent = 'Disabled in Settings';
    return;
  }
  if (currentMode === 'batch') {
    if (batchJobState?.running) {
      saveBtn.disabled = true;
      saveBtn.textContent = `Saving ${batchJobState.completed}/${batchJobState.total}…`;
      return;
    }
    const checkedCount = batchItems.filter((it) => it.checked).length;
    saveBtn.disabled = batchScanning || checkedCount === 0;
    saveBtn.textContent = serverReady
      ? `Save Selected (${checkedCount})`
      : `Queue Selected (${checkedCount})`;
    return;
  }
  // Single-tab mode
  if (saveBtn.textContent === 'Saved ✓' || saveBtn.textContent === 'Queued ✓') return;
  saveBtn.disabled = false;
  if (!serverReady) {
    saveBtn.textContent = 'Queue for IterLit';
  } else if (singleExistingPaper?.has_pdf) {
    saveBtn.textContent = 'Update / Add Supplements';
  } else if (singleExistingPaper && !singleExistingPaper.has_pdf) {
    saveBtn.textContent = 'Attach PDF to Library';
  } else {
    saveBtn.textContent = 'Save to IterLit';
  }
}

function setClipperMode(mode) {
  currentMode = mode === 'batch' ? 'batch' : 'single';
  const isBatch = currentMode === 'batch';
  $('modeTabSingle')?.classList.toggle('active', !isBatch);
  $('modeTabSingle')?.setAttribute('aria-selected', String(!isBatch));
  $('modeTabBatch')?.classList.toggle('active', isBatch);
  $('modeTabBatch')?.setAttribute('aria-selected', String(isBatch));
  $('clipForm')?.classList.toggle('hidden', isBatch);
  $('batchForm')?.classList.toggle('hidden', !isBatch);
  // Hide single-tab existing banner when in batch mode
  if (isBatch) {
    $('existingBanner')?.classList.add('hidden');
  } else if ($('existingBanner')?.textContent) {
    $('existingBanner')?.classList.remove('hidden');
  }
  if (isBatch && !batchScanned && !batchScanning) {
    void scanAllOpenTabs(false);
  }
  syncSaveButtonState();
}

function updateBatchCountBadge() {
  const badge = $('batchCountBadge');
  if (!badge) return;
  if (batchJobState?.running) {
    badge.textContent = `${batchJobState.completed}/${batchJobState.total}`;
    badge.classList.remove('hidden');
    return;
  }
  if (batchItems.length > 0) {
    badge.textContent = String(batchItems.length);
    badge.classList.remove('hidden');
  } else {
    badge.classList.add('hidden');
  }
}

function renderBatchList() {
  const listEl = $('batchList');
  const emptyEl = $('batchEmptyHint');
  const missingBtn = $('batchSelectMissingBtn');
  const summaryEl = $('batchSummaryStrip');
  const bannerEl = $('batchResultBanner');
  if (!listEl) return;

  listEl.innerHTML = '';
  const missingCount = batchItems.filter((it) => it.existingStatus === 'needs_pdf').length;
  const newCount = batchItems.filter((it) => it.existingStatus === 'new').length;
  const downloadedCount = batchItems.filter((it) => it.existingStatus === 'in_library').length;

  if (missingBtn) {
    if (missingCount > 0) {
      missingBtn.textContent = `Needs PDF (${missingCount})`;
      missingBtn.classList.remove('hidden');
    } else {
      missingBtn.classList.add('hidden');
    }
  }

  // Summary strip showing exact counts + quick "Hide downloaded" toggle
  if (summaryEl) {
    if (batchItems.length === 0) {
      summaryEl.classList.add('hidden');
      summaryEl.innerHTML = '';
    } else {
      summaryEl.classList.remove('hidden');
      summaryEl.innerHTML = '';
      const pills = document.createElement('div');
      pills.className = 'batch-summary-pills';
      if (missingCount > 0) {
        const sp = document.createElement('span');
        sp.className = 'batch-pill needs-pdf';
        sp.textContent = `${missingCount} need PDF`;
        pills.appendChild(sp);
      }
      if (newCount > 0) {
        const sp = document.createElement('span');
        sp.className = 'batch-pill new-paper';
        sp.textContent = `${newCount} new`;
        pills.appendChild(sp);
      }
      if (downloadedCount > 0) {
        const sp = document.createElement('span');
        sp.className = 'batch-pill in-lib';
        sp.textContent = `✓ ${downloadedCount} downloaded`;
        pills.appendChild(sp);
      }
      summaryEl.appendChild(pills);

      if (downloadedCount > 0) {
        const hideLbl = document.createElement('label');
        hideLbl.className = 'batch-hide-dl';
        const hideChk = document.createElement('input');
        hideChk.type = 'checkbox';
        hideChk.checked = hideDownloadedInBatch;
        hideChk.addEventListener('change', () => {
          hideDownloadedInBatch = hideChk.checked;
          renderBatchList();
        });
        hideLbl.appendChild(hideChk);
        const hideTxt = document.createElement('span');
        hideTxt.textContent = 'Hide downloaded';
        hideLbl.appendChild(hideTxt);
        summaryEl.appendChild(hideLbl);
      }
    }
  }

  if (batchItems.length === 0 && !batchScanning) {
    emptyEl?.classList.remove('hidden');
  } else {
    emptyEl?.classList.add('hidden');
  }

  const actionableItems = batchItems.filter((it) => it.existingStatus !== 'in_library');
  const downloadedItems = batchItems.filter((it) => it.existingStatus === 'in_library');

  const appendRow = (item) => {
    const jobItem = batchJobState?.items?.[item.key] || null;
    const isAlreadyDl = item.existingStatus === 'in_library';
    const row = document.createElement('div');
    const stCls =
      jobItem?.status === 'saved'
        ? ' status-saved'
        : jobItem?.status === 'partial'
          ? ' status-partial'
          : jobItem?.status === 'error'
            ? ' status-error'
            : '';
    row.className = `batch-row${isAlreadyDl ? ' already-downloaded' : ''}${item.checked ? ' checked' : ''}${stCls}`;

    const chk = document.createElement('input');
    chk.type = 'checkbox';
    chk.checked = Boolean(item.checked);
    chk.disabled = Boolean(batchJobState?.running);
    chk.addEventListener('change', () => {
      item.checked = chk.checked;
      row.classList.toggle('checked', item.checked);
      syncSaveButtonState();
    });

    const main = document.createElement('div');
    main.className = 'batch-row-main';
    main.addEventListener('click', () => {
      if (batchJobState?.running) return;
      item.checked = !item.checked;
      chk.checked = item.checked;
      row.classList.toggle('checked', item.checked);
      syncSaveButtonState();
    });

    const head = document.createElement('div');
    head.className = 'batch-row-head';
    const titleEl = document.createElement('div');
    titleEl.className = 'batch-row-title';
    titleEl.textContent = item.scraped.title || item.scraped.mainPdfLabel || 'Untitled Paper';
    titleEl.title = item.scraped.title || item.scraped.pageUrl || '';
    head.appendChild(titleEl);

    const pill = document.createElement('span');
    if (item.existingStatus === 'needs_pdf') {
      pill.className = 'batch-pill needs-pdf';
      pill.textContent = '↓ Needs PDF';
    } else if (item.existingStatus === 'in_library') {
      pill.className = 'batch-pill in-lib';
      pill.textContent = '✓ Downloaded';
    } else {
      pill.className = 'batch-pill new-paper';
      pill.textContent = 'New';
    }
    head.appendChild(pill);
    main.appendChild(head);

    const metaParts = [];
    if (item.scraped.journal) {
      metaParts.push(
        item.scraped.year ? `${item.scraped.journal} (${item.scraped.year})` : item.scraped.journal
      );
    } else if (item.scraped.year) {
      metaParts.push(String(item.scraped.year));
    } else if (item.scraped.doi) {
      metaParts.push(item.scraped.doi);
    }
    const suppCount = (item.scraped.supplements || []).filter((s) => s.defaultChecked !== false).length;
    const fileParts = [];
    if (item.scraped.mainPdfUrl) fileParts.push(item.pdfTabId ? 'PDF tab' : 'Main PDF');
    if (suppCount > 0) fileParts.push(`${suppCount} supp${suppCount > 1 ? 's' : ''}`);
    if (fileParts.length > 0) metaParts.push(fileParts.join(' + '));
    else metaParts.push('Metadata only');

    const metaEl = document.createElement('div');
    metaEl.className = 'batch-row-meta';
    metaEl.textContent = metaParts.join(' · ');
    main.appendChild(metaEl);

    if (jobItem?.message) {
      const msgEl = document.createElement('div');
      const mCls =
        jobItem.status === 'saved'
          ? 'ok'
          : jobItem.status === 'partial'
            ? 'warn'
            : jobItem.status === 'error'
              ? 'err'
              : 'running';
      msgEl.className = `batch-row-msg ${mCls}`;
      msgEl.textContent = jobItem.message;
      main.appendChild(msgEl);
    }

    const focusBtn = document.createElement('button');
    focusBtn.type = 'button';
    focusBtn.className = 'batch-focus-btn';
    focusBtn.textContent = '↗';
    focusBtn.title = 'Switch to this browser tab';
    focusBtn.addEventListener('click', (ev) => {
      ev.stopPropagation();
      const targetTabId = jobItem?.userTabId || item.pdfTabId || item.tabId;
      if (targetTabId) {
        void chrome.tabs.update(targetTabId, { active: true });
      }
    });

    row.appendChild(chk);
    row.appendChild(main);
    row.appendChild(focusBtn);
    listEl.appendChild(row);
  };

  for (const item of actionableItems) {
    appendRow(item);
  }

  if (downloadedItems.length > 0 && !hideDownloadedInBatch) {
    const divider = document.createElement('div');
    divider.className = 'batch-section-divider';
    divider.textContent = `✓ Already downloaded (${downloadedItems.length})`;
    listEl.appendChild(divider);
    for (const item of downloadedItems) {
      appendRow(item);
    }
  } else if (actionableItems.length === 0 && downloadedItems.length > 0 && hideDownloadedInBatch) {
    const allDoneNote = document.createElement('div');
    allDoneNote.className = 'ed-info-note';
    allDoneNote.textContent = `✓ All ${downloadedItems.length} detected open paper${downloadedItems.length > 1 ? 's are' : ' is'} already downloaded in IterLit!`;
    listEl.appendChild(allDoneNote);
  }

  // Batch job summary banner
  if (bannerEl) {
    if (!batchJobState) {
      bannerEl.className = 'banner hidden';
      bannerEl.textContent = '';
    } else if (batchJobState.running) {
      bannerEl.className = 'banner info';
      bannerEl.textContent = `Importing ${batchJobState.completed}/${batchJobState.total} papers in background… (safe to switch tabs — progress continues automatically)`;
    } else {
      const parts = [];
      if (batchJobState.savedCount > 0) parts.push(`${batchJobState.savedCount} saved`);
      if (batchJobState.partialCount > 0) {
        parts.push(`${batchJobState.partialCount} needed direct PDF tab (click ↗)`);
      }
      if (batchJobState.failedCount > 0) parts.push(`${batchJobState.failedCount} failed`);
      bannerEl.className =
        batchJobState.failedCount > 0
          ? 'banner error'
          : batchJobState.partialCount > 0
            ? 'banner warn'
            : 'banner success';
      bannerEl.textContent = `Batch complete: ${parts.join(' · ') || 'Done'}.`;
    }
  }

  updateBatchCountBadge();
  syncSaveButtonState();
}

const KNOWN_ACADEMIC_HOSTS = [
  'nature.com',
  'sciencedirect.com',
  'sciencedirectassets.com',
  'cell.com',
  'science.org',
  'sciencemag.org',
  'biorxiv.org',
  'medrxiv.org',
  'arxiv.org',
  'springer.com',
  'springernature.com',
  'wiley.com',
  'pnas.org',
  'oup.com',
  'biologists.com',
  'plos.org',
  'elifesciences.org',
  'ncbi.nlm.nih.gov',
  'europepmc.org',
  'embopress.org',
  'rupress.org',
  'jci.org',
  'tandfonline.com',
  'sagepub.com',
  'frontiersin.org',
  'mdpi.com',
  'acs.org',
  'rsc.org',
  'aps.org',
  'ieee.org',
  'acm.org',
  'doi.org',
  'ahajournals.org',
  'cshlp.org',
  'annualreviews.org',
  'bmj.com',
  'thelancet.com',
  'nejm.org',
  'jamanetwork.com',
];

function isKnownAcademicHost(url) {
  try {
    const h = new URL(url).hostname.toLowerCase();
    return KNOWN_ACADEMIC_HOSTS.some((dom) => h === dom || h.endsWith(`.${dom}`));
  } catch {
    return false;
  }
}

function withTimeout(promise, ms, fallbackVal = null) {
  let timer;
  return Promise.race([
    promise.finally(() => clearTimeout(timer)),
    new Promise((resolve) => {
      timer = setTimeout(() => resolve(fallbackVal), ms);
    }),
  ]);
}

function buildFallbackTabEntry(t, tabUrl, cachedArticles) {
  const directPdf = isLikelyPdfUrl(tabUrl);
  const ids = extractPaperIdentifiers(tabUrl);
  const academicUrl = directPdf || hasAnyStrongId(ids) || isKnownAcademicHost(tabUrl);
  if (!academicUrl) return null;

  // Check session cache first so sleeping/discarded article tabs keep their full metadata + supplements!
  const urlKey = normalizeUrlKey(tabUrl);
  const cachedMatch = (cachedArticles || []).find(
    (c) =>
      normalizeUrlKey(c.pageUrl) === urlKey ||
      (hasAnyStrongId(ids) && strongIdsMatch(ids, c.ids || extractPaperIdentifiers(c.pageUrl, c.doi)))
  );
  if (cachedMatch && !directPdf) {
    return {
      tab: t,
      scraped: {
        ...cachedMatch,
        isDirectPdf: false,
      },
    };
  }

  let fallbackTitle = (t.title || '').replace(/\s*[|\-–—]\s*(?:ScienceDirect|Nature|Cell|PubMed|bioRxiv|medRxiv|Science|PNAS|Wiley).*$/i, '').trim();
  if (!fallbackTitle || directPdf) {
    try {
      const seg = decodeURIComponent(new URL(tabUrl).pathname.split('/').pop() || '');
      if (seg && seg.length > 2) {
        fallbackTitle = seg.replace(/\.pdf$/i, '').replace(/[_-]+/g, ' ').trim();
      }
    } catch {
      // keep title
    }
  }
  return {
    tab: t,
    scraped: {
      pageUrl: tabUrl,
      isDirectPdf: directPdf,
      title: fallbackTitle || (directPdf ? 'PDF Document' : tabUrl),
      doi: ids.doi || '',
      journal: '',
      year: null,
      authors: '',
      authors_list: [],
      abstract: '',
      pmid: '',
      volume: '',
      issue: '',
      pages: '',
      mainPdfUrl: directPdf ? tabUrl : '',
      mainPdfLabel: directPdf ? 'PDF tab' : '',
      supplements: [],
      extendedDataCount: 0,
    },
  };
}

async function applyBatchLibraryStatus(items) {
  if (!serverReady || items.length === 0) return;
  let matches = null;

  // 1. Try fast single-call POST /api/clipper/check-batch (3s timeout)
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 3000);
  try {
    const resp = await fetch(`${serverUrl}/api/clipper/check-batch`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      signal: ctrl.signal,
      body: JSON.stringify({
        items: items.map((it) => ({
          key: it.key,
          doi: it.scraped.doi || null,
          title: it.scraped.title || '',
        })),
      }),
    });
    if (resp.ok) {
      const data = await resp.json();
      matches = data.matches || {};
    }
  } catch {
    matches = null;
  } finally {
    clearTimeout(timer);
  }

  // 2. Fallback to GET /api/clipper/status if backend hasn't been restarted since check-batch was added
  if (!matches) {
    matches = {};
    await Promise.allSettled(
      items.slice(0, 20).map(async (it) => {
        if (!it.scraped.doi && !it.scraped.title) return;
        const qs = new URLSearchParams();
        if (it.scraped.doi) qs.set('doi', it.scraped.doi);
        if (it.scraped.title) qs.set('title', it.scraped.title);
        const res = await withTimeout(
          fetch(`${serverUrl}/api/clipper/status?${qs.toString()}`).then((r) => (r.ok ? r.json() : null)),
          2000,
          null
        );
        if (res?.existing_paper) {
          matches[it.key] = {
            paper_id: res.existing_paper.paper_id,
            title: res.existing_paper.title,
            has_pdf: Boolean(res.existing_paper.has_pdf),
          };
        }
      })
    );
  }

  for (const it of items) {
    const match = matches[it.key];
    const badgeTabs = [it.tabId, it.pdfTabId, it.companionTabId].filter(Boolean);
    if (match) {
      it.existingPaper = match;
      if (match.has_pdf) {
        it.existingStatus = 'in_library';
        it.checked = false; // Uncheck papers already complete in Library by default!
        void chrome.runtime.sendMessage({
          type: 'LITREADER_SET_TAB_BADGE',
          tabIds: badgeTabs,
          status: 'downloaded',
          title: match.title || it.scraped.title || '',
        }).catch(() => {});
      } else {
        it.existingStatus = 'needs_pdf';
        it.checked = true;
        void chrome.runtime.sendMessage({
          type: 'LITREADER_SET_TAB_BADGE',
          tabIds: badgeTabs,
          status: 'needs_pdf',
          title: match.title || it.scraped.title || '',
        }).catch(() => {});
      }
    } else {
      it.existingStatus = 'new';
      it.checked = true;
      void chrome.runtime.sendMessage({
        type: 'LITREADER_SET_TAB_BADGE',
        tabIds: badgeTabs,
        status: 'none',
      }).catch(() => {});
    }
  }
}

async function scanAllOpenTabs(force = false) {
  if (batchScanning) return;
  if (batchScanned && !force) return;
  batchScanning = true;
  const statusEl = $('batchScanStatus');
  if (statusEl) {
    statusEl.textContent = 'Scanning open browser tabs…';
    statusEl.classList.remove('hidden');
  }
  syncSaveButtonState();

  try {
    const cachedArticles = await getCachedArticles();

    // Immediately show the active tab right away if it's a recognized paper so the list is NEVER blank!
    if (activeTab?.id && scraped && isScrapedAcademicPaper(scraped) && batchItems.length === 0) {
      batchItems = dedupeAndMergeBatchTabs([{ tab: activeTab, scraped }], cachedArticles);
      renderBatchList();
    }

    const windowTabs = await chrome.tabs.query({ currentWindow: true });
    const candTabs = windowTabs.filter((t) => {
      const u = t.url || t.pendingUrl || '';
      return Boolean(t.id && u && !isNonAcademicUrl(u, serverUrl));
    });

    const scrapeOneTab = async (t) => {
      const tabUrl = t.url || t.pendingUrl || '';
      // Reuse active tab's already-scraped result instantly
      if (activeTab?.id && t.id === activeTab.id && scraped && isScrapedAcademicPaper(scraped)) {
        return { tab: t, scraped };
      }

      // Sleeping / discarded / still-loading tabs can hang executeScript forever in Chrome/Edge!
      // Handle them instantly via URL/title/session cache instead of hanging.
      if (t.discarded || t.status === 'loading') {
        return buildFallbackTabEntry(t, tabUrl, cachedArticles);
      }

      // Strict 1.5s per-tab timeout so a single frozen/PDF tab can NEVER stall All Open Tabs!
      const execResult = await withTimeout(
        chrome.scripting
          .executeScript({
            target: { tabId: t.id },
            func: scrapeActivePage,
          })
          .then((arr) => arr?.[0]?.result || null)
          .catch(() => null),
        1500,
        null
      );

      if (execResult) {
        if (isScrapedAcademicPaper(execResult)) {
          if (!execResult.isDirectPdf) {
            void cacheArticleScrape(t.id, execResult);
          }
          return { tab: t, scraped: execResult };
        }
        return null;
      }

      // executeScript failed or timed out (e.g. Chrome PDF viewer or suspended tab) -> use URL/title fallback
      return buildFallbackTabEntry(t, tabUrl, cachedArticles);
    };

    const settled = await Promise.allSettled(candTabs.slice(0, 40).map((t) => scrapeOneTab(t)));
    const rawEntries = settled
      .filter((r) => r.status === 'fulfilled' && r.value)
      .map((r) => r.value);

    // Always ensure the active tab is present if it was recognized on "This Tab"
    if (
      activeTab?.id &&
      scraped &&
      isScrapedAcademicPaper(scraped) &&
      !rawEntries.some((e) => e.tab.id === activeTab.id)
    ) {
      rawEntries.unshift({ tab: activeTab, scraped });
    }

    const merged = dedupeAndMergeBatchTabs(rawEntries, cachedArticles);
    await applyBatchLibraryStatus(merged);

    // Sort: "Needs PDF" first, then "New", then "In Library"
    const rank = { needs_pdf: 0, new: 1, in_library: 2 };
    merged.sort((a, b) => (rank[a.existingStatus] ?? 1) - (rank[b.existingStatus] ?? 1));

    batchItems = merged;
    batchScanned = true;
    renderBatchList();

    // Non-blocking background enrichment for bioRxiv/medRxiv `.supplementary-material` tabs
    void Promise.allSettled(
      merged.map(async (item) => {
        if (!item.scraped.isDirectPdf) {
          const enr = await enrichBiorxivSupplements(item.scraped);
          if (enr !== item.scraped) {
            item.scraped = enr;
            renderBatchList();
          }
        }
      })
    );
  } finally {
    batchScanning = false;
    statusEl?.classList.add('hidden');
    renderBatchList();
  }
}

async function handleBatchSave() {
  if (clipperDisabledBySettings || batchJobState?.running) return;
  const selected = batchItems.filter((it) => it.checked);
  if (selected.length === 0) return;

  const colId = $('batchCollectionSelect')?.value || '';
  const tags = ($('batchTagsInput')?.value || '')
    .split(',')
    .map((t) => t.trim())
    .filter(Boolean);
  const includeSupplements = Boolean($('batchIncludeSupps')?.checked);

  const jobItems = selected.map((it) => {
    const s = it.scraped;
    return {
      key: it.key,
      title: s.title || 'Clipped Article',
      tabId: it.tabId,
      pdfTabId: it.pdfTabId,
      companionTabId: it.companionTabId,
      mainPdfUrl: s.mainPdfUrl || '',
      supplements: Array.isArray(s.supplements) ? s.supplements : [],
      metadata: {
        title: s.title || 'Clipped Article',
        doi: s.doi || null,
        year: s.year || null,
        authors: s.authors || '',
        authors_list: s.authors_list || [],
        journal: s.journal || '',
        abstract: s.abstract || '',
        pmid: s.pmid || null,
        volume: s.volume || '',
        issue: s.issue || '',
        pages: s.pages || '',
        url: s.pageUrl || '',
      },
    };
  });

  // Optimistic local state until background writes first update
  batchJobState = {
    running: true,
    total: jobItems.length,
    completed: 0,
    savedCount: 0,
    partialCount: 0,
    failedCount: 0,
    items: Object.fromEntries(jobItems.map((j) => [j.key, { status: 'queued', message: 'Starting…' }])),
  };
  renderBatchList();

  try {
    await chrome.runtime.sendMessage({
      type: 'LITREADER_BATCH_START',
      job: {
        serverUrl,
        collectionId: colId,
        tags,
        includeSupplements,
        offlineMode: !serverReady,
        items: jobItems,
      },
    });
  } catch (err) {
    batchJobState = null;
    const bannerEl = $('batchResultBanner');
    if (bannerEl) {
      bannerEl.className = 'banner error';
      bannerEl.textContent = `Could not start batch import: ${String(err)}`;
    }
    renderBatchList();
  }
}

async function handleSave() {
  if (clipperDisabledBySettings) return;
  const saveBtn = $('saveBtn');
  const resBanner = $('resultBanner');
  saveBtn.disabled = true;
  resBanner.className = 'banner hidden';

  const yrVal = parseInt($('yearInput').value.trim(), 10);
  const metaPayload = {
    title: $('titleInput').value.trim() || scraped?.title || 'Clipped Article',
    doi: $('doiInput').value.trim() || null,
    year: Number.isNaN(yrVal) ? null : yrVal,
    authors: $('authorsInput').value.trim() || scraped?.authors || '',
    authors_list: scraped?.authors_list || [],
    journal: $('journalInput').value.trim() || scraped?.journal || '',
    abstract: scraped?.abstract || '',
    pmid: scraped?.pmid || null,
    volume: scraped?.volume || '',
    issue: scraped?.issue || '',
    pages: scraped?.pages || '',
    url: scraped?.pageUrl || activeTab?.url || '',
  };
  const colId = $('collectionSelect').value;
  const tags = $('tagsInput')
    .value.split(',')
    .map((t) => t.trim())
    .filter(Boolean);

  // Offline Queue Path: IterLit is completely closed — save into Chrome storage for automatic sync!
  if (!serverReady) {
    saveBtn.textContent = 'Queueing…';
    try {
      const chkMain = $('chkMainPdf');
      const mainPdfUrl = chkMain && chkMain.checked && scraped?.mainPdfUrl ? scraped.mainPdfUrl : '';
      const suppUrls = Array.from(document.querySelectorAll('.chk-supp:checked'))
        .map((el) => scraped?.supplements?.[Number(el.dataset.idx)]?.url || '')
        .filter(Boolean);
      const res = await chrome.runtime.sendMessage({
        type: 'LITREADER_QUEUE_ADD',
        item: {
          metadata: metaPayload,
          collection_id: colId || '',
          tags,
          mainPdfUrl,
          supplementUrls: suppUrls,
        },
      });
      resBanner.className = 'banner success';
      resBanner.textContent = `Queued offline (${res?.count || 1} waiting). It will automatically import into IterLit as soon as the app or background tray starts.`;
      saveBtn.textContent = 'Queued ✓';
    } catch (err) {
      resBanner.className = 'banner error';
      resBanner.textContent = `Could not queue paper: ${String(err)}`;
      saveBtn.textContent = 'Queue for IterLit';
      saveBtn.disabled = false;
    }
    return;
  }

  saveBtn.textContent = 'Saving…';

  try {
    const form = new FormData();
    form.append('metadata_json', JSON.stringify(metaPayload));
    if (colId) form.append('collection_id', colId);
    form.append('tags_json', JSON.stringify(tags));

    const warnings = [];

    // Fetch main PDF if checked
    const chkMain = $('chkMainPdf');
    if (chkMain && chkMain.checked && scraped?.mainPdfUrl) {
      saveBtn.textContent = 'Fetching main PDF…';
      let pdfRes = await fetchAuthenticatedPdf(scraped.mainPdfUrl, activeTab?.id || null);
      if (!pdfRes.ok && !scraped.isDirectPdf) {
        saveBtn.textContent = 'Opening PDF in background tab…';
        try {
          const tabRes = await chrome.runtime.sendMessage({
            type: 'LITREADER_RESOLVE_PDF_VIA_TAB',
            url: scraped.mainPdfUrl,
            openerTabId: activeTab?.id || null,
          });
          if (tabRes?.ok && tabRes.base64) {
            pdfRes = {
              ok: true,
              blob: base64ToPdfBlob(tabRes.base64),
              filename: tabRes.filename || 'paper.pdf',
            };
          } else if (tabRes?.reason) {
            pdfRes = { ok: false, reason: tabRes.reason };
          }
        } catch {
          // keep original pdfRes
        }
      }
      if (pdfRes.ok && pdfRes.blob) {
        form.append('main_pdf', pdfRes.blob, pdfRes.filename);
      } else {
        warnings.push(`Main PDF could not be fetched directly (${pdfRes.reason || 'blocked'}) — open the PDF tab itself and click Clipper again (supplements & metadata will carry over automatically).`);
      }
    }

    // Fetch checked supplementary PDFs (prefer companion article tab context for same-origin Referer!)
    const suppChecks = Array.from(document.querySelectorAll('.chk-supp:checked'));
    for (let i = 0; i < suppChecks.length; i++) {
      const idx = Number(suppChecks[i].dataset.idx);
      const s = scraped?.supplements?.[idx];
      if (!s) continue;
      saveBtn.textContent = `Fetching supplement ${i + 1}/${suppChecks.length}…`;
      const prefTab = s.isCurrentTab ? (activeTab?.id || null) : (companionTabId || activeTab?.id || null);
      const sRes = await fetchAuthenticatedPdf(s.url, prefTab);
      if (sRes.ok && sRes.blob) {
        form.append('supplement_pdfs', sRes.blob, sRes.filename);
      } else {
        warnings.push(`Skipped supplement "${s.label}" (${sRes.reason || 'blocked'}) — open that supplement PDF tab and click Clipper to attach it directly.`);
      }
    }

    saveBtn.textContent = 'Uploading to IterLit…';
    const resp = await fetch(`${serverUrl}/api/clipper/import`, {
      method: 'POST',
      body: form,
    });
    if (!resp.ok) {
      const errTxt = await resp.text();
      throw new Error(errTxt || `HTTP ${resp.status}`);
    }
    const data = await resp.json();

    const parts = [];
    if (data.attached_to_existing && data.main_pdf_saved) {
      parts.push('Attached PDF to existing reference in IterLit!');
    } else if (data.main_pdf_saved) {
      parts.push('Saved paper & PDF to IterLit!');
    } else if (data.attached_to_existing) {
      parts.push('Updated existing reference in IterLit.');
    } else {
      parts.push('Saved reference metadata to IterLit (no PDF attached yet).');
    }
    if (data.supplements_saved > 0) {
      parts.push(`+${data.supplements_saved} supplementary PDF(s) linked.`);
    }
    if (data.supplements_skipped_duplicates > 0) {
      parts.push(
        `(${data.supplements_skipped_duplicates} duplicate supplement(s) already linked — skipped)`
      );
    }
    if (warnings.length > 0) {
      parts.push(warnings.join(' '));
      resBanner.className = 'banner warn';
    } else {
      resBanner.className = 'banner success';
    }
    resBanner.textContent = parts.join(' ');
    saveBtn.textContent = 'Saved ✓';
    if (data.main_pdf_saved) {
      const badgeTabs = [activeTab?.id, companionTabId].filter(Boolean);
      if (badgeTabs.length > 0) {
        void chrome.runtime.sendMessage({
          type: 'LITREADER_SET_TAB_BADGE',
          tabIds: badgeTabs,
          status: 'downloaded',
          title: metaPayload.title || '',
          clearCache: true,
        }).catch(() => {});
      }
    }
  } catch (err) {
    resBanner.className = 'banner error';
    resBanner.textContent = `Save failed: ${String(err)}`;
    saveBtn.textContent = 'Save to IterLit';
    saveBtn.disabled = false;
  }
}

async function init() {
  const stored = await chrome.storage.local.get(['serverUrl']);
  serverUrl = (stored.serverUrl || DEFAULT_SERVER).replace(/\/+$/, '');
  $('serverUrlInput').value = serverUrl;

  $('toggleSettingsBtn').addEventListener('click', () => {
    $('serverSettingsBox').classList.toggle('hidden');
  });

  $('saveServerUrlBtn').addEventListener('click', async () => {
    const next = $('serverUrlInput').value.trim().replace(/\/+$/, '') || DEFAULT_SERVER;
    serverUrl = next;
    await chrome.storage.local.set({ serverUrl });
    $('serverSettingsBox').classList.add('hidden');
    await checkIterLitConnection();
  });

  $('openAppBtn').addEventListener('click', async () => {
    const btn = $('openAppBtn');
    const origText = btn.textContent;
    btn.disabled = true;
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 2500);
    try {
      const resp = await fetch(`${serverUrl}/api/app/focus`, {
        method: 'POST',
        signal: ctrl.signal,
      });
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      btn.textContent = 'Opened ✓';
      setTimeout(() => {
        btn.textContent = origText;
        btn.disabled = false;
      }, 1500);
    } catch {
      const banner = currentMode === 'batch' ? $('batchResultBanner') : $('resultBanner');
      if (banner) {
        banner.className = 'banner info';
        banner.textContent =
          'IterLit is not running yet — launch the IterLit desktop app to open your library.';
      }
      btn.textContent = origText;
      btn.disabled = false;
    } finally {
      clearTimeout(timer);
    }
  });

  $('saveBtn').addEventListener('click', () => {
    if (currentMode === 'batch') {
      void handleBatchSave();
    } else {
      void handleSave();
    }
  });

  $('modeTabSingle')?.addEventListener('click', () => setClipperMode('single'));
  $('modeTabBatch')?.addEventListener('click', () => setClipperMode('batch'));

  $('batchSelectAllBtn')?.addEventListener('click', () => {
    if (batchJobState?.running) return;
    batchItems.forEach((it) => {
      it.checked = true;
    });
    renderBatchList();
  });
  $('batchSelectMissingBtn')?.addEventListener('click', () => {
    if (batchJobState?.running) return;
    batchItems.forEach((it) => {
      it.checked = it.existingStatus === 'needs_pdf';
    });
    renderBatchList();
  });
  $('batchSelectNoneBtn')?.addEventListener('click', () => {
    if (batchJobState?.running) return;
    batchItems.forEach((it) => {
      it.checked = false;
    });
    renderBatchList();
  });
  $('batchRescanBtn')?.addEventListener('click', async () => {
    if (batchJobState?.running) return;
    batchJobState = null;
    try {
      await chrome.runtime.sendMessage({ type: 'LITREADER_BATCH_CLEAR' });
    } catch {
      // ignore
    }
    await scanAllOpenTabs(true);
  });

  // Live updates when background.js progresses through a batch import
  if (chrome.storage?.onChanged) {
    chrome.storage.onChanged.addListener((changes) => {
      if (BATCH_STATE_KEY in changes) {
        batchJobState = changes[BATCH_STATE_KEY].newValue || null;
        renderBatchList();
      }
    });
  }

  // Inspect active tab
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  activeTab = tab || null;

  if (tab?.id && tab.url && /^https?:\/\//i.test(tab.url)) {
    const directPdfUrl = isLikelyPdfUrl(tab.url);
    try {
      const [{ result }] = await chrome.scripting.executeScript({
        target: { tabId: tab.id },
        func: scrapeActivePage,
      });
      scraped = result;
    } catch {
      // Chrome's built-in PDF viewer blocks executeScript on some PDF tabs — handle directly!
      let fallbackTitle = tab.title || 'PDF Document';
      if (directPdfUrl) {
        try {
          fallbackTitle = decodeURIComponent(new URL(tab.url).pathname.split('/').pop() || fallbackTitle)
            .replace(/\.pdf$/i, '')
            .replace(/[_-]+/g, ' ');
        } catch {
          // keep tab.title
        }
      }
      scraped = {
        pageUrl: tab.url,
        isDirectPdf: directPdfUrl,
        title: fallbackTitle,
        doi: (tab.url.match(/10\.\d{4,9}\/[-._;()/:A-Za-z0-9]+/i) || [''])[0],
        journal: '',
        year: null,
        authors: '',
        authors_list: [],
        abstract: '',
        pmid: '',
        volume: '',
        issue: '',
        pages: '',
        mainPdfUrl: directPdfUrl ? tab.url : '',
        mainPdfLabel: directPdfUrl ? 'Current PDF tab' : '',
        supplements: [],
        extendedDataCount: 0,
      };
    }
  }

  const populateFormFromScraped = () => {
    if (!scraped) return;
    $('titleInput').value = scraped.title || '';
    $('doiInput').value = scraped.doi || '';
    $('yearInput').value = scraped.year ? String(scraped.year) : '';
    $('authorsInput').value = scraped.authors || '';
    $('journalInput').value = scraped.journal || '';
    renderDetectedFiles();
  };

  populateFormFromScraped();

  // If on an article page: cache its metadata + supplements for instant handoff if user opens PDF tab next,
  // and enrich bioRxiv/medRxiv article pages with their `.supplementary-material` tab!
  if (scraped && !scraped.isDirectPdf) {
    await cacheArticleScrape(tab?.id || null, scraped);
    const enriched = await enrichBiorxivSupplements(scraped);
    if (enriched !== scraped) {
      scraped = enriched;
      await cacheArticleScrape(tab?.id || null, scraped);
      populateFormFromScraped();
    }
  }

  // If on a direct PDF tab: run 3-layer companion-article lookup (open tab -> session cache -> article HTML)
  // so metadata & supplementary PDFs are detected even from the PDF tab!
  if (scraped && scraped.isDirectPdf && tab?.url) {
    setCompanionNote('Looking up companion article page for metadata & supplements…', true);
    const companionRes = await resolveCompanionArticleForPdfTab(tab, scraped);
    if (companionRes) {
      companionTabId = companionRes.tabId || null;
      scraped = mergePdfTabWithCompanion(scraped, companionRes);
      populateFormFromScraped();
      const suppCount = (scraped.supplements || []).length;
      if (scraped.isCurrentTabSupplement) {
        setCompanionNote(
          `✓ Recognized as a supplementary PDF via ${companionRes.sourceLabel} — will attach to parent paper.`
        );
      } else if (suppCount > 0) {
        setCompanionNote(
          `✓ Linked to ${companionRes.sourceLabel} — found ${suppCount} supplementary PDF${suppCount > 1 ? 's' : ''}.`
        );
      } else {
        setCompanionNote(`✓ Linked to ${companionRes.sourceLabel} — full metadata imported.`);
      }
    } else {
      setCompanionNote('');
    }
  }

  await checkIterLitConnection();

  // Check if a background batch job is currently running (or just finished within 3 minutes)
  try {
    const bRes = await chrome.runtime.sendMessage({ type: 'LITREADER_BATCH_STATE' });
    const st = bRes?.state || null;
    if (st && (st.running || (st.finishedAt && Date.now() - st.finishedAt < 3 * 60 * 1000))) {
      batchJobState = st;
      if (st.running) {
        setClipperMode('batch');
      }
    }
  } catch {
    // ignore
  }

  // Silently pre-scan open tabs in the background so the "All Open Tabs (N)" badge is immediately ready!
  void scanAllOpenTabs(false);
}

void init();
