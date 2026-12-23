/* IterLit Cite — Microsoft Word Office.js Taskpane Controller
 *
 * Works both inside Microsoft Word (Windows / Mac / Word Online via Office.js)
 * and in Browser Preview Mode when opened directly at /word-addin/taskpane.html.
 *
 * Word storage strategy (preserved for full backwards compatibility with existing .docx files):
 *   - Every inserted citation is a Word ContentControl with a short tag `lr_c_<id>`
 *     (always well under Word's 64-character OOXML w:tag limit).
 *   - The bibliography block is a Word ContentControl with tag `lr_bib`.
 *   - Full citation metadata ({ version, style_id, clusters }) is stored directly
 *     inside the .docx file via Word Custom XML Parts (namespace urn:litreader:cite:v1),
 *     with automatic fallback to document customProperties for older hosts.
 */

(function () {
  "use strict";

  const XML_NAMESPACE = "urn:litreader:cite:v1";
  const CITE_TAG_PREFIX = "lr_c_";
  const BIB_TAG = "lr_bib";
  const CUSTOM_PROP_KEY = "LitReaderCiteMeta";
  const CITED_FILTER_VALUE = "__cited__";

  const URL_PARAMS = new URLSearchParams(window.location.search || "");
  const FORCE_DEMO_MODE = URL_PARAMS.get("demo") === "1";

  function isLocalhostOrigin(origin) {
    return /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(:\d+)?$/i.test(String(origin || ""));
  }

  function sanitizeApiOverride(raw) {
    if (!raw) return "";
    try {
      const u = new URL(raw);
      if (u.protocol === "https:" || u.protocol === "http:") {
        return u.origin;
      }
    } catch {
      // ignore invalid override
    }
    return "";
  }

  // Active API base (same-origin when running locally; auto-discovered localhost bridge when hosted remotely)
  let apiBase =
    sanitizeApiOverride(URL_PARAMS.get("api")) ||
    (isLocalhostOrigin(window.location.origin) ? window.location.origin : "https://localhost:8443");
  let activeEventSource = null;

  // Built-in Demo Library & 11-style client-side formatter (used when IterLit Desktop is not running
  // or when `?demo=1` is opened, ensuring Microsoft AppSource reviewers & first-time users can test fully)
  const DEMO_STYLES = [
    { id: "nature", name: "Nature", category: "numeric", example_intext: "…lineage tracing¹⁻³.", example_bib: "1. Qiu, C. et al. Title. Nature 626, 1084–1093 (2024)." },
    { id: "cell", name: "Cell / Cell Reports / Dev. Cell", category: "author-year", example_intext: "(Minoux and Rijli, 2009; Qiu et al., 2024)", example_bib: "Minoux, M., and Rijli, F.M. (2009). Title. Dev. Cell 136, 637–651." },
    { id: "science", name: "Science", category: "numeric", example_intext: "…early organogenesis (1–3).", example_bib: "1. A. Kicheva et al., Title. Science 345, 1254927 (2014)." },
    { id: "pnas", name: "PNAS", category: "numeric", example_intext: "…neural crest patterning (1–3).", example_bib: "1. A. Kicheva et al., Title. Proc. Natl. Acad. Sci. U.S.A. 119, 123–130 (2022)." },
    { id: "development", name: "Development", category: "author-year", example_intext: "(Minoux and Rijli, 2009)", example_bib: "Minoux, M. and Rijli, F. M. (2009). Title. Development 136, 637–651." },
    { id: "elife", name: "eLife", category: "author-year", example_intext: "(Minoux and Rijli, 2009; Qiu et al., 2024)", example_bib: "Minoux M, Rijli FM. 2009. Title. eLife 136:637–651." },
    { id: "plos", name: "PLOS Biology / PLOS ONE", category: "numeric", example_intext: "…mouse gastrulation [1–3].", example_bib: "1. Qiu C, Martin BK, Welsh IC. Title. PLOS Biol. 2024;20(4):e3001234." },
    { id: "apa", name: "APA 7th Edition", category: "author-year", example_intext: "(Minoux & Rijli, 2009; Qiu et al., 2024)", example_bib: "Minoux, M., & Rijli, F. M. (2009). Title. Development, 136(4), 637–651." },
    { id: "vancouver", name: "Vancouver (ICMJE)", category: "numeric", example_intext: "…lineage tracing (1–3).", example_bib: "1. Qiu C, Martin BK. Title. Nature. 2024;626:1084–1093." },
    { id: "harvard", name: "Harvard", category: "author-year", example_intext: "(Minoux and Rijli, 2009)", example_bib: "Minoux, M. and Rijli, F.M. (2009) 'Title', Development, 136(4), pp. 637–651." },
    { id: "ieee", name: "IEEE", category: "numeric", example_intext: "…lineage tracing [1]–[3].", example_bib: '[1] C. Qiu et al., "Title," Nature, vol. 626, pp. 1084–1093, 2024.' },
  ];

  const DEMO_COLLECTIONS = [
    { id: "demo_devbio", name: "Developmental Biology (Sample)", paper_count: 3 },
    { id: "demo_atlases", name: "Single-Cell Atlases (Sample)", paper_count: 2 },
  ];

  const DEMO_PAPERS = [
    {
      paper_id: "demo_qiu_2024",
      title: "A single-cell time-lapse of mouse prenatal development from gastrula to birth",
      authors: "Chengxiang Qiu, Beth K. Martin, Ian C. Welsh, Riza M. Daza, Truc-Mai Le, Xingfan Huang, Jay Shendure",
      short_authors: "Qiu et al.",
      year: 2024,
      journal: "Nature",
      volume: "626",
      pages: "1084–1093",
      doi: "10.1038/s41586-024-07069-w",
      collection_ids: ["demo_atlases", "demo_devbio"],
    },
    {
      paper_id: "demo_pijuansala_2019",
      title: "A single-cell molecular map of mouse gastrulation and early organogenesis",
      authors: "Blanca Pijuan-Sala, Jonathan A. Griffiths, Carolina Guibentif, Tom W. Hiscock, Wajid Jawaid, Berthold Göttgens, John C. Marioni",
      short_authors: "Pijuan-Sala et al.",
      year: 2019,
      journal: "Nature",
      volume: "566",
      pages: "490–495",
      doi: "10.1038/s41586-019-0933-9",
      collection_ids: ["demo_atlases"],
    },
    {
      paper_id: "demo_kicheva_2014",
      title: "Coordination of progenitor specification and growth in mouse and chick spinal cord",
      authors: "Anna Kicheva, Tobias Bollenbach, Ana Ribeiro, Helena Pérez Valle, Robin Lovell-Badge, Vasso Episkopou, James Briscoe",
      short_authors: "Kicheva et al.",
      year: 2014,
      journal: "Science",
      volume: "345",
      pages: "1254927",
      doi: "10.1126/science.1254927",
      collection_ids: ["demo_devbio"],
    },
    {
      paper_id: "demo_minoux_2009",
      title: "Molecular mechanisms of cranial neural crest cell migration and patterning in craniofacial development",
      authors: "Maryline Minoux, Filippo M. Rijli",
      short_authors: "Minoux & Rijli",
      year: 2009,
      journal: "Development",
      volume: "137",
      pages: "2605–2621",
      doi: "10.1242/dev.040048",
      collection_ids: ["demo_devbio"],
    },
    {
      paper_id: "demo_sulston_1983",
      title: "The embryonic cell lineage of the nematode Caenorhabditis elegans",
      authors: "John E. Sulston, Einhard Schierenberg, John G. White, J. Nichol Thomson",
      short_authors: "Sulston et al.",
      year: 1983,
      journal: "Developmental Biology",
      volume: "100",
      pages: "64–119",
      doi: "10.1016/0012-1606(83)90201-4",
      collection_ids: ["demo_devbio"],
    },
  ];

  // Application state
  const state = {
    inWord: false,
    demoMode: false,
    styles: [],
    papers: [],
    papersById: {},
    collections: [],
    searchQuery: "",
    styleFilterQuery: "",
    collectionId: "",
    // Draft selection for inserting a new citation: array of { paper_id, prefix, suffix, locator, suppress_author }
    draftItems: [],
    showDraftOptions: false,
    // Currently selected existing Word cluster for editing-at-cursor
    editingClusterId: null,
    editingItems: [],
    showEditOptions: false,
    // Persisted document metadata (mirrors Word CustomXmlPart or browser sandbox)
    docMeta: {
      version: 1,
      style_id: "nature",
      clusters: {}, // clusterId -> { items: [...] }
    },
    // Ordered list of active clusterIds in document appearance order
    orderedClusterIds: [],
    // Last formatted response from /api/word/format
    lastFormatted: null,
    // Last scanned Mendeley/Zotero items
    legacyItems: [],
    legacyMatches: [],
    // Browser preview sandbox document chunks
    sandboxHasBib: false,
    // Guard against concurrent inserts/syncs overlapping Word.run calls
    busyWordOp: false,
    // Last seen comma-separated body lr_c_* tags to detect Undo/Delete/Paste in Word
    lastBodyClusterSig: "",
  };

  // Serialize Word mutations & syncs so rapid clicks or DocumentSelectionChanged never interleave
  let wordOpQueue = Promise.resolve();
  function enqueueWordOp(fn) {
    const run = wordOpQueue.then(fn, fn);
    wordOpQueue = run.catch(() => {});
    return run;
  }

  // DOM helpers
  const $ = (id) => document.getElementById(id);

  function uid(len = 8) {
    const chars = "abcdefghijklmnopqrstuvwxyz0123456789";
    let out = "";
    for (let i = 0; i < len; i++) {
      out += chars[Math.floor(Math.random() * chars.length)];
    }
    return out;
  }

  function escapeHtml(str) {
    return String(str || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  let toastTimer = null;
  function showToast(msg, kind = "") {
    const el = $("toast");
    el.textContent = msg;
    el.className = "toast" + (kind ? " " + kind : "");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      el.classList.add("hidden");
    }, 3400);
  }

  function setStatus(text, kind = "") {
    const el = $("connection-status");
    el.textContent = text;
    el.className = "brand-sub" + (kind ? " " + kind : "");
  }

  // ---------- Client-side Demo Formatter (for Offline / AppSource Review Mode) ----------
  function compressNumericRanges(nums) {
    const sorted = Array.from(new Set(nums)).sort((a, b) => a - b);
    const parts = [];
    let i = 0;
    while (i < sorted.length) {
      let j = i;
      while (j + 1 < sorted.length && sorted[j + 1] === sorted[j] + 1) j++;
      if (j - i >= 2) parts.push(`${sorted[i]}–${sorted[j]}`);
      else if (j - i === 1) parts.push(`${sorted[i]},${sorted[j]}`);
      else parts.push(String(sorted[i]));
      i = j + 1;
    }
    return parts.join(",");
  }

  function formatDemoResponse(styleId, clusters) {
    const style = DEMO_STYLES.find((s) => s.id === styleId) || DEMO_STYLES[0];
    const paperMap = {};
    for (const p of DEMO_PAPERS) paperMap[p.paper_id] = p;
    for (const [k, v] of Object.entries(state.papersById)) {
      if (!paperMap[k]) paperMap[k] = v;
    }

    const citedOrder = [];
    const seen = new Set();
    for (const cl of clusters || []) {
      for (const it of cl.items || []) {
        if (it.paper_id && !seen.has(it.paper_id)) {
          seen.add(it.paper_id);
          citedOrder.push(it.paper_id);
        }
      }
    }

    const isNumeric = style.category === "numeric";
    const orderedIds = isNumeric
      ? citedOrder
      : citedOrder.slice().sort((a, b) => {
          const pa = paperMap[a] || {};
          const pb = paperMap[b] || {};
          return (
            String(pa.short_authors || a).localeCompare(String(pb.short_authors || b)) ||
            (pa.year || 0) - (pb.year || 0)
          );
        });

    const numByPid = {};
    orderedIds.forEach((pid, idx) => {
      numByPid[pid] = idx + 1;
    });

    const formattedClusters = (clusters || []).map((cl) => {
      const items = cl.items || [];
      if (isNumeric) {
        const nums = items.map((it) => numByPid[it.paper_id] || 0).filter((n) => n > 0);
        const core = compressNumericRanges(nums);
        let text = core;
        let html = core;
        if (style.id === "nature") {
          text = core;
          html = `<sup>${escapeHtml(core)}</sup>`;
        } else if (style.id === "science" || style.id === "pnas" || style.id === "vancouver") {
          text = `(${core})`;
          html = escapeHtml(text);
        } else if (style.id === "ieee") {
          text = nums.map((n) => `[${n}]`).join(", ");
          html = escapeHtml(text);
        } else {
          text = `[${core}]`;
          html = escapeHtml(text);
        }
        return { cluster_id: cl.cluster_id, text, html };
      }

      const useAmp = style.id === "apa";
      const italicEtAl = style.id === "development";
      const textParts = [];
      const htmlParts = [];
      for (const it of items) {
        const p = paperMap[it.paper_id];
        const rawAuth = p ? p.short_authors : it.paper_id;
        const authTxt = useAmp ? rawAuth : rawAuth.replace(" & ", " and ");
        const yr = p && p.year ? String(p.year) : "n.d.";
        const pref = (it.prefix || "").trim();
        const loc = (it.locator || "").trim();
        const suff = (it.suffix || "").trim();
        const bodyTxt = it.suppress_author ? yr : `${authTxt}, ${yr}`;
        const bodyHtml = it.suppress_author
          ? escapeHtml(yr)
          : italicEtAl
          ? `${escapeHtml(authTxt).replace("et al.", "<i>et al.</i>")}, ${escapeHtml(yr)}`
          : escapeHtml(bodyTxt);
        const tailTxt = [loc, suff].filter(Boolean).join(", ");
        const fullTxt = `${pref ? pref + " " : ""}${bodyTxt}${tailTxt ? ", " + tailTxt : ""}`;
        const fullHtml = `${pref ? escapeHtml(pref) + " " : ""}${bodyHtml}${
          tailTxt ? ", " + escapeHtml(tailTxt) : ""
        }`;
        textParts.push(fullTxt);
        htmlParts.push(fullHtml);
      }
      return {
        cluster_id: cl.cluster_id,
        text: `(${textParts.join("; ")})`,
        html: `(${htmlParts.join("; ")})`,
      };
    });

    const bibEntries = orderedIds.map((pid, idx) => {
      const p = paperMap[pid] || { title: pid, authors: "Unknown", year: "", journal: "", volume: "", pages: "" };
      const num = idx + 1;
      const prefixTxt = style.id === "ieee" ? `[${num}] ` : isNumeric ? `${num}. ` : "";
      const volPages = p.volume ? `${p.volume}${p.pages ? ", " + p.pages : ""}` : "";
      const text = `${prefixTxt}${p.authors} (${p.year || "n.d."}). ${p.title}. ${p.journal || ""} ${volPages}.`
        .replace(/\s+/g, " ")
        .trim();
      const html = `${escapeHtml(prefixTxt)}${escapeHtml(p.authors)} (${escapeHtml(
        p.year || "n.d."
      )}). ${escapeHtml(p.title)}. <i>${escapeHtml(p.journal || "")}</i> ${
        p.volume ? `<b>${escapeHtml(p.volume)}</b>${p.pages ? ", " + escapeHtml(p.pages) : ""}` : ""
      }.`;
      return { index: num, paper_id: pid, text, html };
    });

    return {
      style,
      clusters: formattedClusters,
      bibliography: {
        text: bibEntries.map((e) => e.text).join("\n"),
        html: bibEntries.map((e) => `<p>${e.html}</p>`).join(""),
        entries: bibEntries,
      },
    };
  }

  async function probeApiCandidate(baseUrl, timeoutMs = 1800) {
    const ctrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    const timer = ctrl ? setTimeout(() => ctrl.abort(), timeoutMs) : null;
    try {
      const res = await fetch(baseUrl + "/api/word/styles", {
        cache: "no-store",
        signal: ctrl ? ctrl.signal : undefined,
      });
      if (!res.ok) return false;
      const data = await res.json();
      return Array.isArray(data && data.styles);
    } catch {
      return false;
    } finally {
      if (timer) clearTimeout(timer);
    }
  }

  async function discoverLocalApiBase() {
    const override = sanitizeApiOverride(URL_PARAMS.get("api"));
    if (override) {
      return (await probeApiCandidate(override, 2500)) ? override : null;
    }
    if (isLocalhostOrigin(window.location.origin)) {
      return (await probeApiCandidate(window.location.origin, 2500))
        ? window.location.origin
        : null;
    }
    // Hosted remotely (e.g. Microsoft AppSource / Cloudflare Pages / GitHub Pages / Word Online):
    // try local HTTPS listener first, then loopback HTTP (allowed by Chromium/Edge WebView2 PNA)
    const candidates = ["https://localhost:8443", "http://127.0.0.1:8000"];
    for (const c of candidates) {
      if (await probeApiCandidate(c, 1800)) {
        return c;
      }
    }
    return null;
  }

  // ---------- API helpers ----------
  async function apiGet(path) {
    if (state.demoMode) {
      if (path.startsWith("/api/word/styles")) {
        return { styles: DEMO_STYLES };
      }
      if (path.startsWith("/api/word/papers")) {
        const qs = path.includes("?") ? path.split("?")[1] : "";
        const sp = new URLSearchParams(qs);
        const q = (sp.get("q") || "").trim().toLowerCase();
        const cid = sp.get("collection_id") || "";
        const filtered = DEMO_PAPERS.filter((p) => {
          if (cid && !(p.collection_ids || []).includes(cid)) return false;
          if (!q) return true;
          return `${p.title} ${p.authors} ${p.journal} ${p.year} ${p.doi || ""}`
            .toLowerCase()
            .includes(q);
        });
        return { papers: filtered, collections: DEMO_COLLECTIONS };
      }
    }
    const res = await fetch(apiBase + path, { cache: "no-store" });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    return res.json();
  }

  async function apiPost(path, body) {
    if (state.demoMode) {
      if (path === "/api/word/format") {
        return formatDemoResponse(body?.style_id || "nature", body?.clusters || []);
      }
      if (path === "/api/word/match-legacy") {
        const items = body?.items || [];
        return {
          matched_count: 0,
          unmatched_count: items.length,
          imported_count: 0,
          matches: items.map((it) => ({
            title: it.title || "Legacy Reference",
            year: it.issued?.["date-parts"]?.[0]?.[0] || "",
            doi: it.DOI || it.doi || "",
            matched_paper_id: null,
            imported: false,
          })),
        };
      }
      if (path === "/api/word/open-in-iterlit" || path === "/api/word/open-in-litreader") {
        const p = state.papersById[body?.paper_id];
        if (p && p.doi) {
          window.open("https://doi.org/" + encodeURIComponent(p.doi), "_blank", "noopener");
        }
        return { has_pdf: false, demo: true };
      }
    }
    const res = await fetch(apiBase + path, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    if (!res.ok) {
      const txt = await res.text().catch(() => "");
      throw new Error(txt || `HTTP ${res.status}`);
    }
    return res.json();
  }

  // ---------- Word Metadata Persistence (CustomXmlPart + fallback) ----------
  function encodeXmlPayload(obj) {
    const json = JSON.stringify(obj);
    // Base64 UTF-8 so XML never chokes on special characters in prefixes/titles
    const bytes = new TextEncoder().encode(json);
    let bin = "";
    bytes.forEach((b) => {
      bin += String.fromCharCode(b);
    });
    return `<litreader xmlns="${XML_NAMESPACE}">${btoa(bin)}</litreader>`;
  }

  function decodeXmlPayload(xmlStr) {
    const match = String(xmlStr || "").match(/<litreader[^>]*>([\s\S]*?)<\/litreader>/i);
    if (!match) return null;
    const raw = match[1].trim();
    if (!raw) return null;
    try {
      const bin = atob(raw);
      const bytes = new Uint8Array(bin.length);
      for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
      const json = new TextDecoder().decode(bytes);
      return JSON.parse(json);
    } catch {
      try {
        return JSON.parse(raw);
      } catch {
        return null;
      }
    }
  }

  async function loadDocMetaFromWord(context) {
    // 1. Preferred: Word Custom XML Parts (unlimited size, stored cleanly in .docx)
    try {
      if (context.document.customXmlParts) {
        const parts = context.document.customXmlParts.getByNamespace(XML_NAMESPACE);
        parts.load("items");
        await context.sync();
        if (parts.items.length > 0) {
          const xmlRes = parts.items[parts.items.length - 1].getXml();
          await context.sync();
          const parsed = decodeXmlPayload(xmlRes.value);
          if (parsed && typeof parsed === "object") {
            state.docMeta = {
              version: 1,
              style_id: parsed.style_id || "nature",
              clusters: parsed.clusters || {},
            };
            return;
          }
        }
      }
    } catch {
      // Fall through to customProperties fallback
    }

    // 2. Fallback: Document Custom Properties (for older Word builds)
    try {
      const prop = context.document.properties.customProperties.getItemOrNullObject(CUSTOM_PROP_KEY);
      prop.load("value");
      await context.sync();
      if (!prop.isNullObject && prop.value) {
        const parsed = JSON.parse(String(prop.value));
        if (parsed && typeof parsed === "object") {
          state.docMeta = {
            version: 1,
            style_id: parsed.style_id || "nature",
            clusters: parsed.clusters || {},
          };
        }
      }
    } catch {
      // Fresh document with no IterLit citations yet
    }
  }

  async function saveDocMetaToWord(context) {
    const xmlStr = encodeXmlPayload(state.docMeta);
    try {
      if (context.document.customXmlParts) {
        const parts = context.document.customXmlParts.getByNamespace(XML_NAMESPACE);
        parts.load("items");
        await context.sync();
        for (const p of parts.items) {
          p.delete();
        }
        context.document.customXmlParts.add(xmlStr);
        await context.sync();
        return;
      }
    } catch {
      // Fall back to customProperties
    }

    try {
      context.document.properties.customProperties.add(
        CUSTOM_PROP_KEY,
        JSON.stringify(state.docMeta)
      );
      await context.sync();
    } catch (err) {
      console.warn("Could not persist IterLit metadata:", err);
    }
  }

  /**
   * Write formatted bibliography HTML into a Word ContentControl and explicitly normalize
   * EVERY paragraph inside it to Word's `Normal` style (preventing Word's `Heading 2`
   * blue/larger-font style from bleeding onto the final bibliography paragraph!).
   */
  async function writeBibliographyToControl(context, bibControl, bibHtml, docFontName, docFontSize) {
    const safeSize = docFontSize >= 7 && docFontSize <= 24 ? docFontSize : 10.5;
    const fontStyleAttr =
      (docFontName ? `font-family:'${docFontName.replace(/'/g, "")}',sans-serif;` : "") +
      `font-size:${safeSize}pt;color:#000000;`;
    const wrappedBib = `<div style="${fontStyleAttr}">${bibHtml}</div>`;

    // Clear any leftover Heading 2 style before replacing HTML
    try {
      const preParas = bibControl.paragraphs;
      preParas.load("items");
      await context.sync();
      for (const pr of preParas.items) {
        pr.styleBuiltIn = Word.BuiltInStyleName.normal;
      }
    } catch {
      // ignore
    }

    bibControl.insertHtml(wrappedBib, Word.InsertLocation.replace);
    await context.sync();

    // Ensure every inserted bibliography paragraph (especially the final one!) is clean Normal text
    try {
      const postParas = bibControl.paragraphs;
      postParas.load("items");
      await context.sync();
      for (const pr of postParas.items) {
        pr.styleBuiltIn = Word.BuiltInStyleName.normal;
        pr.leftIndent = 22;
        pr.firstLineIndent = -22;
        pr.spaceAfter = 5;
        pr.font.color = "#000000";
        pr.font.superscript = false;
        pr.font.subscript = false;
        if (docFontName) pr.font.name = docFontName;
        pr.font.size = safeSize;
      }
      await context.sync();
    } catch {
      // ignore on older Word hosts
    }
  }

  /**
   * Collect all IterLit citation ContentControls and Bibliography control across the document body
   * as well as footnotes, endnotes, and section headers/footers (when supported by the Word host).
   */
  async function collectAllWordControls(context) {
    const allControls = [];
    const bodyControls = context.document.body.contentControls;
    bodyControls.load("items/tag,items/id");

    // Optionally scan footnotes / endnotes / headers / footers without breaking older WordApi 1.3 hosts
    let footnotes = null;
    let endnotes = null;
    let sections = null;
    try {
      if (context.document.body.footnotes) {
        footnotes = context.document.body.footnotes;
        footnotes.load("items");
      }
    } catch {
      footnotes = null;
    }
    try {
      if (context.document.body.endnotes) {
        endnotes = context.document.body.endnotes;
        endnotes.load("items");
      }
    } catch {
      endnotes = null;
    }
    try {
      if (context.document.sections) {
        sections = context.document.sections;
        sections.load("items");
      }
    } catch {
      sections = null;
    }

    await context.sync();
    const bodyCids = [];
    const bodySeen = new Set();
    for (const cc of bodyControls.items || []) {
      allControls.push(cc);
      const t = String(cc.tag || "");
      if (t.startsWith(CITE_TAG_PREFIX)) {
        const cid = t.slice(CITE_TAG_PREFIX.length);
        if (state.docMeta.clusters[cid] && !bodySeen.has(cid)) {
          bodySeen.add(cid);
          bodyCids.push(cid);
        }
      }
    }
    state.lastBodyClusterSig = bodyCids.join(",");

    // Load secondary story ContentControls in a single extra sync when present
    const extraCollections = [];
    try {
      for (const fn of (footnotes && footnotes.items) || []) {
        const ccs = fn.body.contentControls;
        ccs.load("items/tag,items/id");
        extraCollections.push(ccs);
      }
    } catch {
      // ignore on unsupported hosts
    }
    try {
      for (const en of (endnotes && endnotes.items) || []) {
        const ccs = en.body.contentControls;
        ccs.load("items/tag,items/id");
        extraCollections.push(ccs);
      }
    } catch {
      // ignore on unsupported hosts
    }
    try {
      for (const sec of (sections && sections.items) || []) {
        for (const hType of [Word.HeaderFooterType.primary, Word.HeaderFooterType.firstPage]) {
          try {
            const hcc = sec.getHeader(hType).contentControls;
            hcc.load("items/tag,items/id");
            extraCollections.push(hcc);
          } catch {
            // ignore
          }
          try {
            const fcc = sec.getFooter(hType).contentControls;
            fcc.load("items/tag,items/id");
            extraCollections.push(fcc);
          } catch {
            // ignore
          }
        }
      }
    } catch {
      // ignore on unsupported hosts
    }

    if (extraCollections.length > 0) {
      try {
        await context.sync();
        for (const col of extraCollections) {
          for (const cc of col.items || []) {
            allControls.push(cc);
          }
        }
      } catch {
        // Non-fatal: body controls were already collected cleanly
      }
    }

    return allControls;
  }

  // ---------- Core Sync & Reformat Engine ----------
  async function syncAndFormatDocument(options = {}) {
    return enqueueWordOp(() => syncAndFormatDocumentImpl(options));
  }

  async function syncAndFormatDocumentImpl(options = {}) {
    const { quiet = false, preserveClusterIds = [] } = options;
    const preserveSet = new Set(preserveClusterIds.filter(Boolean));

    if (!state.inWord) {
      // Browser Preview Mode
      const activeIds = state.orderedClusterIds.filter((cid) => state.docMeta.clusters[cid]);
      state.orderedClusterIds = activeIds;
      const clustersPayload = activeIds.map((cid) => ({
        cluster_id: cid,
        items: state.docMeta.clusters[cid].items || [],
      }));
      const formatted = await apiPost("/api/word/format", {
        style_id: state.docMeta.style_id,
        clusters: clustersPayload,
      });
      state.lastFormatted = formatted;
      renderAllViews();
      if (!quiet) showToast(`Formatted with ${formatted.style.name}`, "success");
      return formatted;
    }

    let formattedResult = null;
    try {
      await Word.run(async (context) => {
        const allControls = await collectAllWordControls(context);

        // Collect IterLit citation controls in exact appearance order in the document
        const citeControls = [];
        let bibControl = null;
        const seenClusterIds = new Set();

        for (const cc of allControls) {
          const tag = String(cc.tag || "");
          if (tag.startsWith(CITE_TAG_PREFIX)) {
            const cid = tag.slice(CITE_TAG_PREFIX.length);
            if (state.docMeta.clusters[cid]) {
              citeControls.push({ cc, cid });
              seenClusterIds.add(cid);
            }
          } else if (tag === BIB_TAG) {
            bibControl = cc;
          }
        }

        // Preserve any cluster that was just inserted (e.g. inside a floating Text Box / shape
        // that Word's body.contentControls cannot enumerate) so its metadata & badge are never lost.
        const extraOrderedIds = [];
        for (const cid of preserveSet) {
          if (state.docMeta.clusters[cid] && !seenClusterIds.has(cid)) {
            seenClusterIds.add(cid);
            extraOrderedIds.push(cid);
          }
        }

        // Prune orphaned metadata for citations deleted manually in Word
        for (const cid of Object.keys(state.docMeta.clusters)) {
          if (!seenClusterIds.has(cid)) {
            delete state.docMeta.clusters[cid];
          }
        }

        const orderedUniqueIds = [];
        const addedOrd = new Set();
        for (const { cid } of citeControls) {
          if (!addedOrd.has(cid)) {
            addedOrd.add(cid);
            orderedUniqueIds.push(cid);
          }
        }
        for (const cid of extraOrderedIds) {
          if (!addedOrd.has(cid)) {
            addedOrd.add(cid);
            orderedUniqueIds.push(cid);
          }
        }

        state.orderedClusterIds = orderedUniqueIds;
        const clustersPayload = orderedUniqueIds.map((cid) => ({
          cluster_id: cid,
          items: state.docMeta.clusters[cid].items || [],
        }));

        // Detect manuscript's native body font so formatted HTML (italics / bibliography) matches seamlessly
        let docFontName = "";
        let docFontSize = 0;
        try {
          context.document.body.font.load("name,size");
          await context.sync();
          docFontName = context.document.body.font.name || "";
          docFontSize = Number(context.document.body.font.size || 0);
        } catch {
          // fallback cleanly to Word defaults
        }

        // Ask local IterLit backend to format every citation + bibliography
        formattedResult = await apiPost("/api/word/format", {
          style_id: state.docMeta.style_id,
          clusters: clustersPayload,
        });
        state.lastFormatted = formattedResult;

        const fontStyleAttr =
          (docFontName ? `font-family:'${docFontName.replace(/'/g, "")}',sans-serif;` : "") +
          (docFontSize >= 7 && docFontSize <= 24 ? `font-size:${docFontSize}pt;` : "");

        // Update every citation ContentControl in place with native font preservation!
        const formattedByCid = {};
        for (const fc of formattedResult.clusters || []) {
          formattedByCid[fc.cluster_id] = fc;
        }
        for (const { cc, cid } of citeControls) {
          const fc = formattedByCid[cid];
          if (!fc) continue;
          const rawHtml = String(fc.html || "");
          const rawText = String(fc.text || "");
          const isPureSup = /^<sup>[^<>]+<\/sup>$/i.test(rawHtml.trim());
          const hasTags = /<[a-z][\s\S]*?>/i.test(rawHtml);

          try {
            if (isPureSup) {
              // Nature-style superscript: apply superscript ONLY to the inner range so surrounding typing never inherits superscript!
              cc.font.superscript = false;
              const inner = cc.insertText(rawText, Word.InsertLocation.replace);
              inner.font.superscript = true;
            } else if (!hasTags) {
              // Plain text citation (Cell, Science, PNAS, PLOS, APA, Vancouver, eLife, IEEE, Harvard):
              // native insertText guarantees 100% exact paragraph font, size, and color!
              cc.font.superscript = false;
              const inner = cc.insertText(rawText, Word.InsertLocation.replace);
              inner.font.superscript = false;
            } else {
              // Contains inline italics (e.g. Development `et al.`): wrap with manuscript font so Word never falls back to Times New Roman
              cc.font.superscript = false;
              const wrapped = fontStyleAttr
                ? `<span style="${fontStyleAttr}">${rawHtml}</span>`
                : rawHtml;
              const inner = cc.insertHtml(wrapped, Word.InsertLocation.replace);
              inner.font.superscript = false;
            }
          } catch (ccErr) {
            console.warn("Skipping locked/stale citation control:", cid, ccErr);
          }
        }

        // Automatically update existing Bibliography ContentControl if present
        if (bibControl) {
          try {
            const bibHtml =
              formattedResult.bibliography && formattedResult.bibliography.html
                ? formattedResult.bibliography.html
                : "<p><i>No IterLit citations in document.</i></p>";
            await writeBibliographyToControl(context, bibControl, bibHtml, docFontName, docFontSize);
          } catch (bibErr) {
            console.warn("Bibliography update warning:", bibErr);
          }
        }

        await saveDocMetaToWord(context);
        await context.sync();
      });
    } finally {
      // Always re-render side panel badges/document tab even if a secondary Word step failed
      renderAllViews();
    }

    if (!quiet && formattedResult) {
      showToast(`Updated ${state.orderedClusterIds.length} citation(s) (${formattedResult.style.name})`, "success");
    }
    return formattedResult;
  }

  /**
   * Move the Word typing cursor cleanly OUTSIDE and BEHIND a citation ContentControl
   * and reset Word's active typing font to normal baseline (non-superscript), so
   * continuing to type or pressing Enter immediately uses normal body text size.
   *
   * Note: `ContentControl.insertText` only accepts Replace/Start/End, NOT After —
   * so we must call `insertText` on `cc.getRange(Word.RangeLocation.after)`!
   */
  async function placeCursorOutsideCitation(clusterId) {
    if (!state.inWord) return;
    try {
      await Word.run(async (context) => {
        const controls = context.document.body.contentControls.getByTag(CITE_TAG_PREFIX + clusterId);
        controls.load("items");
        await context.sync();
        if (!controls.items.length) return;
        const cc = controls.items[0];
        const afterRange = cc.getRange(Word.RangeLocation.after);

        let trailingText = "";
        try {
          const para = cc.paragraphs.getFirst();
          const tail = afterRange.expandTo(para.getRange(Word.RangeLocation.end));
          tail.load("text");
          await context.sync();
          // Strip paragraph break `\r` / `\n` so end-of-paragraph isn't mistaken for whitespace
          trailingText = String(tail.text || "").replace(/[\r\n]+/g, "");
        } catch {
          trailingText = "";
        }

        const startsWithPunctOrSpace = /^[ \t.,;:!?)}\]]/.test(trailingText);
        if (!startsWithPunctOrSpace) {
          // Insert a normal baseline space strictly OUTSIDE and BEHIND the ContentControl
          const spacer = afterRange.insertText(" ", Word.InsertLocation.replace);
          spacer.font.superscript = false;
          spacer.font.subscript = false;
          await context.sync();
          spacer.select(Word.SelectionMode.end);
          await context.sync();
        } else {
          // Punctuation or space already follows — jump cursor right behind the citation, baseline font
          const caret = cc.getRange(Word.RangeLocation.after);
          caret.font.superscript = false;
          caret.font.subscript = false;
          caret.select(Word.SelectionMode.end);
          await context.sync();
        }
      });
    } catch (err) {
      console.warn("placeCursorOutsideCitation fallback:", err);
      // Ultra-safe minimal fallback: just place cursor immediately after the ContentControl
      try {
        await Word.run(async (context) => {
          const controls = context.document.body.contentControls.getByTag(CITE_TAG_PREFIX + clusterId);
          controls.load("items");
          await context.sync();
          if (!controls.items.length) return;
          const afterRange = controls.items[0].getRange(Word.RangeLocation.after);
          const spacer = afterRange.insertText(" ", Word.InsertLocation.replace);
          spacer.font.superscript = false;
          spacer.font.subscript = false;
          await context.sync();
          spacer.select(Word.SelectionMode.end);
          await context.sync();
        });
      } catch (err2) {
        console.warn("placeCursorOutsideCitation fallback 2 failed:", err2);
      }
    }
  }

  async function returnFocusToDocument() {
    if (!state.inWord) return;
    // 1. Blur any focused button/input inside the WebView2 taskpane
    try {
      if (document.activeElement && typeof document.activeElement.blur === "function") {
        document.activeElement.blur();
      }
    } catch {
      // ignore
    }
    // 2. Native Office.js Word Desktop window activation (WordApiDesktop 1.4+)
    try {
      if (
        typeof Office !== "undefined" &&
        Office.context &&
        Office.context.requirements &&
        Office.context.requirements.isSetSupported("WordApiDesktop", "1.4")
      ) {
        await Word.run(async (context) => {
          context.document.activeWindow.activate();
          await context.sync();
        });
      }
    } catch {
      // ignore on unsupported Office hosts
    }
    // 3. Guaranteed Windows Desktop keyboard-focus handoff to Word's _WwG canvas via local bridge
    if (!state.demoMode && apiBase) {
      try {
        await apiPost("/api/word/focus-document", {});
      } catch {
        // Non-fatal fallback if bridge is unavailable
      }
    }
  }

  // ---------- Insert New Citation ----------
  async function insertNewCitation() {
    if (state.draftItems.length === 0 || state.busyWordOp) return;

    const clusterId = uid(8);
    const itemsCopy = state.draftItems.map((it) => ({
      paper_id: it.paper_id,
      prefix: (it.prefix || "").trim(),
      suffix: (it.suffix || "").trim(),
      locator: (it.locator || "").trim(),
      suppress_author: !!it.suppress_author,
    }));

    state.busyWordOp = true;
    const insertBtn = $("btn-insert-citation");
    if (insertBtn) insertBtn.disabled = true;

    let insertedInWord = false;
    try {
      await enqueueWordOp(async () => {
        state.docMeta.clusters[clusterId] = { items: itemsCopy };

        if (!state.inWord) {
          state.orderedClusterIds.push(clusterId);
          state.draftItems = [];
          state.showDraftOptions = false;
          await syncAndFormatDocumentImpl({ quiet: true, preserveClusterIds: [clusterId] });
          showToast("Citation inserted into preview document", "success");
          return;
        }

        await Word.run(async (context) => {
          let targetRange = context.document.getSelection();
          // Guard against accidentally nesting a new citation inside an existing IterLit ContentControl
          try {
            const parentCc = targetRange.parentContentControlOrNullObject;
            parentCc.load("tag");
            await context.sync();
            if (!parentCc.isNullObject && String(parentCc.tag || "").startsWith(CITE_TAG_PREFIX)) {
              targetRange = parentCc.getRange(Word.RangeLocation.after);
            }
          } catch {
            // proceed with current selection
          }

          const cc = targetRange.insertContentControl();
          cc.tag = CITE_TAG_PREFIX + clusterId;
          cc.title = "IterLit Citation";
          cc.appearance = Word.ContentControlAppearance.boundingBox;
          cc.insertText("[…]", Word.InsertLocation.replace);
          await saveDocMetaToWord(context);
          await context.sync();
          insertedInWord = true;
        });

        state.draftItems = [];
        state.showDraftOptions = false;
        if (!state.orderedClusterIds.includes(clusterId)) {
          state.orderedClusterIds.push(clusterId);
        }
        await syncAndFormatDocumentImpl({ quiet: true, preserveClusterIds: [clusterId] });
        await placeCursorOutsideCitation(clusterId);
        showToast("Citation inserted", "success");
        await returnFocusToDocument();
      });
    } catch (err) {
      if (!insertedInWord) {
        delete state.docMeta.clusters[clusterId];
      }
      renderAllViews();
      showToast("Insert failed: " + err.message, "error");
    } finally {
      state.busyWordOp = false;
      renderDraftTray();
    }
  }

  // ---------- Edit / Delete Existing Citation at Cursor ----------
  async function detectCursorCitation() {
    if (!state.inWord || state.busyWordOp) return;
    try {
      let needsResync = false;
      await Word.run(async (context) => {
        const sel = context.document.getSelection();
        const parentCc = sel.parentContentControlOrNullObject;
        parentCc.load("tag");
        const bodyControls = context.document.body.contentControls;
        bodyControls.load("items/tag");
        await context.sync();

        if (!parentCc.isNullObject && String(parentCc.tag || "").startsWith(CITE_TAG_PREFIX)) {
          const cid = String(parentCc.tag).slice(CITE_TAG_PREFIX.length);
          const cl = state.docMeta.clusters[cid];
          if (cl && state.editingClusterId !== cid) {
            state.editingClusterId = cid;
            state.editingItems = (cl.items || []).map((x) => ({ ...x }));
            renderEditBar();
            renderPapersList();
          }
        } else if (state.editingClusterId) {
          state.editingClusterId = null;
          state.editingItems = [];
          renderEditBar();
          renderPapersList();
        }

        // Detect when user deleted, pasted, or Ctrl+Z undid a citation directly in Word
        const liveBodyCids = [];
        const seen = new Set();
        for (const cc of bodyControls.items || []) {
          const t = String(cc.tag || "");
          if (t.startsWith(CITE_TAG_PREFIX)) {
            const cid = t.slice(CITE_TAG_PREFIX.length);
            if (state.docMeta.clusters[cid] && !seen.has(cid)) {
              seen.add(cid);
              liveBodyCids.push(cid);
            }
          }
        }
        const liveSig = liveBodyCids.join(",");
        if (liveSig !== state.lastBodyClusterSig) {
          needsResync = true;
        }
      });

      if (needsResync && !state.busyWordOp) {
        await syncAndFormatDocument({ quiet: true });
      }
    } catch {
      // Ignore transient Word selection read errors
    }
  }

  async function saveEditedCitation() {
    const cid = state.editingClusterId;
    if (!cid) return;
    if (state.editingItems.length === 0) {
      await deleteEditedCitation();
      return;
    }
    state.docMeta.clusters[cid] = {
      items: state.editingItems.map((it) => ({
        paper_id: it.paper_id,
        prefix: (it.prefix || "").trim(),
        suffix: (it.suffix || "").trim(),
        locator: (it.locator || "").trim(),
        suppress_author: !!it.suppress_author,
      })),
    };
    state.editingClusterId = null;
    state.editingItems = [];
    state.showEditOptions = false;
    renderEditBar();
    await syncAndFormatDocument({ quiet: true });
    await placeCursorOutsideCitation(cid);
    showToast("Citation updated", "success");
    await returnFocusToDocument();
  }

  async function deleteEditedCitation() {
    const cid = state.editingClusterId;
    if (!cid) return;
    try {
      if (state.inWord) {
        await Word.run(async (context) => {
          const controls = context.document.body.contentControls.getByTag(CITE_TAG_PREFIX + cid);
          controls.load("items");
          await context.sync();
          for (const cc of controls.items) {
            cc.delete(false);
          }
          await context.sync();
        });
      }
      delete state.docMeta.clusters[cid];
      state.orderedClusterIds = state.orderedClusterIds.filter((id) => id !== cid);
      state.editingClusterId = null;
      state.editingItems = [];
      renderEditBar();
      await syncAndFormatDocument({ quiet: true });
      showToast("Citation removed", "success");
      await returnFocusToDocument();
    } catch (err) {
      showToast("Could not remove citation: " + err.message, "error");
    }
  }

  // ---------- Insert / Update Bibliography ----------
  async function insertOrUpdateBibliography() {
    try {
      const formatted = await syncAndFormatDocument({ quiet: true });
      const bibHtml =
        formatted && formatted.bibliography && formatted.bibliography.html
          ? formatted.bibliography.html
          : "<p><i>No IterLit citations in document yet.</i></p>";

      if (!state.inWord) {
        state.sandboxHasBib = true;
        renderSandboxPreview();
        switchTab("document");
        showToast("Bibliography updated in preview", "success");
        return;
      }

      await Word.run(async (context) => {
        let docFontName = "";
        let docFontSize = 0;
        try {
          context.document.body.font.load("name,size");
          await context.sync();
          docFontName = context.document.body.font.name || "";
          docFontSize = Number(context.document.body.font.size || 0);
        } catch {
          // ignore
        }
        const fontStyleAttr =
          (docFontName ? `font-family:'${docFontName.replace(/'/g, "")}',sans-serif;` : "") +
          (docFontSize >= 7 && docFontSize <= 24 ? `font-size:${docFontSize}pt;` : "");
        const wrappedBib = fontStyleAttr
          ? `<div style="${fontStyleAttr}">${bibHtml}</div>`
          : bibHtml;

        const existing = context.document.body.contentControls.getByTag(BIB_TAG);
        existing.load("items");
        await context.sync();

        if (existing.items.length > 0) {
          await writeBibliographyToControl(context, existing.items[0], bibHtml, docFontName, docFontSize);
        } else {
          const sel = context.document.getSelection();
          const p = sel.insertParagraph("References", Word.InsertLocation.after);
          p.styleBuiltIn = Word.BuiltInStyleName.heading2;
          const bodyP = p.insertParagraph("", Word.InsertLocation.after);
          // Explicitly reset to Normal immediately so Heading 2 never bleeds into the bibliography!
          bodyP.styleBuiltIn = Word.BuiltInStyleName.normal;
          const cc = bodyP.insertContentControl();
          cc.tag = BIB_TAG;
          cc.title = "IterLit Bibliography";
          cc.appearance = Word.ContentControlAppearance.boundingBox;
          await context.sync();
          await writeBibliographyToControl(context, cc, bibHtml, docFontName, docFontSize);
        }
      });

      showToast("Bibliography inserted & synced", "success");
      await returnFocusToDocument();
    } catch (err) {
      showToast("Bibliography error: " + err.message, "error");
    }
  }

  async function openPaperInIterLit(paperId) {
    if (!paperId) return;
    if (state.demoMode) {
      const p = state.papersById[paperId];
      if (p && p.doi) {
        window.open("https://doi.org/" + p.doi, "_blank", "noopener,noreferrer");
        showToast("Opened sample paper DOI (Demo Mode)");
      } else {
        showToast("Demo paper — connect IterLit Desktop to open local PDFs");
      }
      return;
    }
    try {
      const res = await apiPost("/api/word/open-in-iterlit", { paper_id: paperId });
      showToast(
        res.has_pdf
          ? "Opened in IterLit"
          : "Opened paper details in IterLit Library",
        "success"
      );
    } catch (err) {
      showToast("Could not open in IterLit: " + err.message, "error");
    }
  }

  async function selectCitationInWord(clusterId) {
    if (!state.inWord) {
      state.editingClusterId = clusterId;
      state.editingItems = (state.docMeta.clusters[clusterId]?.items || []).map((x) => ({ ...x }));
      switchTab("references");
      renderEditBar();
      renderPapersList();
      return;
    }
    try {
      let found = false;
      await Word.run(async (context) => {
        const controls = context.document.body.contentControls.getByTag(CITE_TAG_PREFIX + clusterId);
        controls.load("items");
        await context.sync();
        if (controls.items.length > 0) {
          controls.items[0].select();
          await context.sync();
          found = true;
        }
      });
      if (found) {
        await returnFocusToDocument();
      }
    } catch (err) {
      showToast("Could not jump to citation: " + err.message, "error");
    }
  }

  // ---------- Mendeley / Zotero Legacy Citation Scanner ----------
  function extractCslCitationsFromOoxml(ooxml) {
    // Word OOXML splits field instruction text across <w:instrText> runs; concatenate them first
    const instrMatches = ooxml.match(/<w:instrText[^>]*>[\s\S]*?<\/w:instrText>/gi) || [];
    const combined = instrMatches
      .map((tag) =>
        tag
          .replace(/<[^>]+>/g, "")
          .replace(/&quot;/g, '"')
          .replace(/&amp;/g, "&")
          .replace(/&lt;/g, "<")
          .replace(/&gt;/g, ">")
      )
      .join("");

    const itemsByKey = new Map();
    const marker = "CSL_CITATION";
    let idx = 0;

    while ((idx = combined.indexOf(marker, idx)) !== -1) {
      const braceStart = combined.indexOf("{", idx + marker.length);
      if (braceStart === -1) break;
      let depth = 0;
      let inStr = false;
      let esc = false;
      let endPos = -1;
      for (let i = braceStart; i < combined.length; i++) {
        const ch = combined[i];
        if (inStr) {
          if (esc) {
            esc = false;
          } else if (ch === "\\") {
            esc = true;
          } else if (ch === '"') {
            inStr = false;
          }
        } else {
          if (ch === '"') inStr = true;
          else if (ch === "{") depth++;
          else if (ch === "}") {
            depth--;
            if (depth === 0) {
              endPos = i;
              break;
            }
          }
        }
      }
      if (endPos === -1) {
        idx = braceStart + 1;
        continue;
      }
      const rawJson = combined.slice(braceStart, endPos + 1);
      idx = endPos + 1;
      try {
        const parsed = JSON.parse(rawJson);
        const citeItems = parsed.citationItems || [];
        for (const ci of citeItems) {
          const itemData = ci.itemData || ci;
          if (!itemData || typeof itemData !== "object") continue;
          const key =
            (itemData.DOI || itemData.doi || "").toLowerCase() ||
            (itemData.title || "").toLowerCase();
          if (key && !itemsByKey.has(key)) {
            itemsByKey.set(key, itemData);
          }
        }
      } catch {
        // Skip malformed chunk
      }
    }

    return Array.from(itemsByKey.values());
  }

  async function scanLegacyCitations(importMissing = false) {
    const outEl = $("legacy-results");
    outEl.classList.remove("hidden");
    outEl.innerHTML = '<div class="empty-state compact">Scanning document fields…</div>';

    try {
      let cslItems = state.legacyItems;
      if (!importMissing) {
        if (state.inWord) {
          let ooxml = "";
          await Word.run(async (context) => {
            const res = context.document.body.getOoxml();
            await context.sync();
            ooxml = res.value || "";
          });
          cslItems = extractCslCitationsFromOoxml(ooxml);
        } else {
          // Sample demo payload in Browser Preview Mode so user can preview migration UI
          cslItems = [];
        }
        state.legacyItems = cslItems;
      }

      if (cslItems.length === 0) {
        outEl.innerHTML =
          '<div class="empty-state compact">No Mendeley or Zotero <code>CSL_CITATION</code> fields found in this document.</div>';
        return;
      }

      const resp = await apiPost("/api/word/match-legacy", {
        items: cslItems,
        import_missing: importMissing,
      });
      state.legacyMatches = resp.matches || [];

      if (importMissing && resp.imported_count > 0) {
        await loadPapers();
        showToast(
          `Imported ${resp.imported_count} reference(s) into IterLit` +
            (resp.auto_download_queued ? ` (${resp.auto_download_queued} downloading PDF)` : ""),
          "success"
        );
      }

      renderLegacyResults(resp);
    } catch (err) {
      outEl.innerHTML = `<div class="empty-state compact">Scan failed: ${escapeHtml(err.message)}</div>`;
    }
  }

  function renderLegacyResults(resp) {
    const outEl = $("legacy-results");
    const matches = resp.matches || [];
    const missingCount = resp.unmatched_count || 0;

    let html = `<div class="legacy-summary">Found ${matches.length} Mendeley/Zotero reference(s): ${resp.matched_count} in IterLit, ${missingCount} missing.</div>`;
    if (missingCount > 0) {
      html += `<button id="btn-import-legacy" class="btn-primary btn-sm">Import ${missingCount} Missing Reference(s) to IterLit</button>`;
    }

    for (const m of matches) {
      const ok = !!m.matched_paper_id;
      const badge = ok
        ? `<span class="legacy-badge matched">${m.imported ? "Imported" : "In Library"}</span>`
        : `<span class="legacy-badge missing">Not in Library</span>`;
      html += `
        <div class="legacy-item">
          <div style="display:flex;justify-content:space-between;align-items:flex-start;gap:6px;">
            <div>${badge}<strong>${escapeHtml(m.title || m.doi || "Untitled")}</strong></div>
            ${ok ? `<button class="link-btn legacy-cite-btn" data-pid="${escapeHtml(m.matched_paper_id)}">+ Cite</button>` : ""}
          </div>
          <div style="color:#64748b;margin-top:2px;">${m.year ? m.year + " · " : ""}${escapeHtml(m.doi || "")}</div>
        </div>
      `;
    }

    outEl.innerHTML = html;
    const importBtn = $("btn-import-legacy");
    if (importBtn) {
      importBtn.addEventListener("click", () => scanLegacyCitations(true));
    }
    outEl.querySelectorAll(".legacy-cite-btn").forEach((b) => {
      b.addEventListener("click", () => {
        const pid = b.dataset.pid;
        if (!pid) return;
        const target = getActiveSelectionTarget();
        if (!target.some((x) => x.paper_id === pid)) {
          target.push({ paper_id: pid, prefix: "", suffix: "", locator: "", suppress_author: false });
        }
        switchTab("references");
        renderAllViews();
        showToast("Added to citation selection");
      });
    });
  }

  // ---------- Library & Style Loading ----------
  async function loadStyles() {
    const data = await apiGet("/api/word/styles");
    state.styles = data.styles || [];
    renderStylesList();
    updateFooterStyleName();
  }

  async function loadPapers() {
    const params = new URLSearchParams();
    if (state.searchQuery.trim()) params.set("q", state.searchQuery.trim());
    if (state.collectionId && state.collectionId !== CITED_FILTER_VALUE) {
      params.set("collection_id", state.collectionId);
    }
    const qs = params.toString() ? "?" + params.toString() : "";
    const data = await apiGet("/api/word/papers" + qs);
    state.papers = data.papers || [];
    for (const p of state.papers) {
      state.papersById[p.paper_id] = p;
    }
    if (Array.isArray(data.collections)) {
      state.collections = data.collections;
      renderCollectionSelect();
    }
    renderPapersList();
  }

  function getCitedOrderMap() {
    const map = new Map();
    const bibEntries = state.lastFormatted?.bibliography?.entries || [];
    for (const e of bibEntries) {
      if (e.paper_id && !map.has(e.paper_id)) {
        map.set(e.paper_id, Number(e.index) || map.size + 1);
      }
    }
    // Always backfill any cluster paper present in orderedClusterIds / docMeta that isn't in bibEntries yet
    for (const cid of state.orderedClusterIds) {
      const cl = state.docMeta.clusters[cid];
      if (!cl) continue;
      for (const it of cl.items || []) {
        if (it.paper_id && !map.has(it.paper_id)) {
          map.set(it.paper_id, map.size + 1);
        }
      }
    }
    return map;
  }

  // ---------- UI Rendering ----------
  function renderCollectionSelect() {
    const sel = $("collection-select");
    const prev = state.collectionId;
    const citedCount = getCitedOrderMap().size;
    let html = '<option value="">All References</option>';
    html += `<option value="${CITED_FILTER_VALUE}">Cited in This Document (${citedCount})</option>`;
    for (const c of state.collections) {
      html += `<option value="${escapeHtml(c.id)}">${escapeHtml(c.name)} (${c.paper_count})</option>`;
    }
    sel.innerHTML = html;
    sel.value = prev;
  }

  function paperShortLabel(paperId) {
    const p = state.papersById[paperId];
    if (!p) return paperId;
    return `${p.short_authors}${p.year ? ", " + p.year : ""}`;
  }

  function getActiveSelectionTarget() {
    return state.editingClusterId ? state.editingItems : state.draftItems;
  }

  function togglePaperSelection(paperId) {
    const target = getActiveSelectionTarget();
    const idx = target.findIndex((x) => x.paper_id === paperId);
    if (idx >= 0) {
      target.splice(idx, 1);
    } else {
      target.push({
        paper_id: paperId,
        prefix: "",
        suffix: "",
        locator: "",
        suppress_author: false,
      });
    }
    if (state.editingClusterId) {
      renderEditBar();
    } else {
      renderDraftTray();
    }
    renderPapersList();
  }

  function renderPapersList() {
    const listEl = $("papers-list");
    const activeSet = new Set(getActiveSelectionTarget().map((x) => x.paper_id));
    const citedMap = getCitedOrderMap();

    let visiblePapers = state.papers;
    if (state.collectionId === CITED_FILTER_VALUE) {
      visiblePapers = state.papers
        .filter((p) => citedMap.has(p.paper_id))
        .slice()
        .sort((a, b) => (citedMap.get(a.paper_id) || 9999) - (citedMap.get(b.paper_id) || 9999));
    }

    $("library-count").textContent = `${visiblePapers.length} paper${visiblePapers.length === 1 ? "" : "s"}`;

    if (!visiblePapers.length) {
      listEl.innerHTML =
        state.collectionId === CITED_FILTER_VALUE
          ? '<div class="empty-state">No cited references in this document match your filter yet.</div>'
          : '<div class="empty-state">No matching papers in your IterLit library.</div>';
      return;
    }

    const frag = document.createDocumentFragment();
    for (const p of visiblePapers) {
      const checked = activeSet.has(p.paper_id);
      const citedIdx = citedMap.get(p.paper_id);
      const isCited = citedIdx !== undefined;
      const retractTip = p.retraction_note || "Flagged as retracted (Retraction Watch). Verify before citing.";
      const row = document.createElement("div");
      row.className = "paper-row" + (checked ? " selected" : "");
      row.innerHTML = `
        <input type="checkbox" ${checked ? "checked" : ""} aria-label="Select paper" />
        <div class="paper-body">
          <div class="paper-title">${escapeHtml(p.title)}</div>
          <div class="paper-meta">
            ${p.is_retracted ? `<span class="retracted-tag" title="${escapeHtml(retractTip)}">RETRACTED</span>` : ""}
            ${isCited ? `<span class="cited-tag">Cited #${citedIdx}</span>` : ""}
            <span class="paper-meta-text">
              <span>${escapeHtml(p.short_authors)}</span>${p.year ? `<span> (${p.year})</span>` : ""}${p.journal ? ` · <span class="paper-journal">${escapeHtml(p.journal)}</span>` : ""}
            </span>
          </div>
        </div>
        <button class="paper-open-btn" title="Open in IterLit" aria-label="Open in IterLit">↗</button>
      `;
      row.addEventListener("click", (ev) => {
        if (ev.target.tagName !== "INPUT" && !ev.target.closest(".paper-open-btn")) {
          togglePaperSelection(p.paper_id);
        }
      });
      row.querySelector("input").addEventListener("change", () => {
        togglePaperSelection(p.paper_id);
      });
      row.querySelector(".paper-open-btn").addEventListener("click", (ev) => {
        ev.stopPropagation();
        void openPaperInIterLit(p.paper_id);
      });
      frag.appendChild(row);
    }
    listEl.innerHTML = "";
    listEl.appendChild(frag);
  }

  function renderItemOptionsInto(containerEl, itemsArr) {
    containerEl.innerHTML = itemsArr
      .map(
        (it, idx) => `
        <div class="opt-item">
          <div class="opt-item-title">${escapeHtml(paperShortLabel(it.paper_id))}</div>
          <div class="opt-grid">
            <input type="text" data-idx="${idx}" data-field="prefix" placeholder="Prefix (e.g. see)" value="${escapeHtml(it.prefix)}" />
            <input type="text" data-idx="${idx}" data-field="locator" placeholder="Locator (e.g. Fig. 2)" value="${escapeHtml(it.locator)}" />
            <input type="text" data-idx="${idx}" data-field="suffix" placeholder="Suffix" value="${escapeHtml(it.suffix)}" />
            <label class="opt-check">
              <input type="checkbox" data-idx="${idx}" data-field="suppress_author" ${it.suppress_author ? "checked" : ""} />
              Suppress author
            </label>
          </div>
        </div>
      `
      )
      .join("");

    containerEl.querySelectorAll("input").forEach((inp) => {
      inp.addEventListener("input", () => {
        const i = Number(inp.dataset.idx);
        const f = inp.dataset.field;
        if (inp.type === "checkbox") {
          itemsArr[i][f] = inp.checked;
        } else {
          itemsArr[i][f] = inp.value;
        }
      });
    });
  }

  function renderDraftTray() {
    const tray = $("draft-tray");
    const btn = $("btn-insert-citation");
    const count = state.draftItems.length;

    btn.disabled = count === 0 || !!state.editingClusterId;
    btn.textContent = count > 0 ? `Insert Citation (${count})` : "Insert Citation";

    if (count === 0 || state.editingClusterId) {
      tray.classList.add("hidden");
      return;
    }

    tray.classList.remove("hidden");
    $("draft-label").textContent = `Selected (${count})`;

    const chipsEl = $("draft-chips");
    const retractedSelected = state.draftItems
      .map((it) => state.papersById[it.paper_id])
      .filter((p) => p && p.is_retracted);
    chipsEl.innerHTML =
      state.draftItems
        .map(
          (it, idx) => `
        <span class="chip">
          ${idx > 0 ? `<button class="chip-move" data-idx="${idx}" data-dir="-1" title="Move left">‹</button>` : ""}
          <span>${escapeHtml(paperShortLabel(it.paper_id))}</span>
          ${idx < state.draftItems.length - 1 ? `<button class="chip-move" data-idx="${idx}" data-dir="1" title="Move right">›</button>` : ""}
          <button class="chip-remove" data-idx="${idx}" title="Remove">×</button>
        </span>
      `
        )
        .join("") +
      (retractedSelected.length > 0
        ? `<div class="retracted-warn-box"><strong>Retraction Warning:</strong> ${escapeHtml(
            retractedSelected[0].retraction_note ||
              "A selected paper is flagged as retracted. Verify before citing."
          )}</div>`
        : "");

    chipsEl.querySelectorAll(".chip-remove").forEach((b) => {
      b.addEventListener("click", () => {
        state.draftItems.splice(Number(b.dataset.idx), 1);
        renderDraftTray();
        renderPapersList();
      });
    });
    chipsEl.querySelectorAll(".chip-move").forEach((b) => {
      b.addEventListener("click", () => {
        const i = Number(b.dataset.idx);
        const j = i + Number(b.dataset.dir);
        if (j >= 0 && j < state.draftItems.length) {
          const tmp = state.draftItems[i];
          state.draftItems[i] = state.draftItems[j];
          state.draftItems[j] = tmp;
          renderDraftTray();
        }
      });
    });

    const optsEl = $("draft-options");
    if (!state.showDraftOptions) {
      optsEl.classList.add("hidden");
      return;
    }
    optsEl.classList.remove("hidden");
    renderItemOptionsInto(optsEl, state.draftItems);
  }

  function renderEditBar() {
    const bar = $("edit-cluster-bar");
    if (!state.editingClusterId) {
      bar.classList.add("hidden");
      renderDraftTray();
      return;
    }
    bar.classList.remove("hidden");
    $("draft-tray").classList.add("hidden");
    $("btn-insert-citation").disabled = true;

    const wrap = $("edit-cluster-items");
    wrap.innerHTML = state.editingItems
      .map(
        (it, idx) => `
        <span class="chip">
          ${idx > 0 ? `<button class="chip-move" data-idx="${idx}" data-dir="-1" title="Move left">‹</button>` : ""}
          <span>${escapeHtml(paperShortLabel(it.paper_id))}</span>
          ${idx < state.editingItems.length - 1 ? `<button class="chip-move" data-idx="${idx}" data-dir="1" title="Move right">›</button>` : ""}
          <button class="chip-open" data-pid="${escapeHtml(it.paper_id)}" title="Open in IterLit">↗</button>
          <button class="chip-remove" data-idx="${idx}" title="Remove from citation">×</button>
        </span>
      `
      )
      .join("");
    wrap.querySelectorAll(".chip-open").forEach((b) => {
      b.addEventListener("click", () => {
        void openPaperInIterLit(b.dataset.pid);
      });
    });
    wrap.querySelectorAll(".chip-remove").forEach((b) => {
      b.addEventListener("click", () => {
        state.editingItems.splice(Number(b.dataset.idx), 1);
        renderEditBar();
        renderPapersList();
      });
    });
    wrap.querySelectorAll(".chip-move").forEach((b) => {
      b.addEventListener("click", () => {
        const i = Number(b.dataset.idx);
        const j = i + Number(b.dataset.dir);
        if (j >= 0 && j < state.editingItems.length) {
          const tmp = state.editingItems[i];
          state.editingItems[i] = state.editingItems[j];
          state.editingItems[j] = tmp;
          renderEditBar();
        }
      });
    });

    const optsEl = $("edit-cluster-options");
    if (!state.showEditOptions) {
      optsEl.classList.add("hidden");
      return;
    }
    optsEl.classList.remove("hidden");
    renderItemOptionsInto(optsEl, state.editingItems);
  }

  function updateFooterStyleName() {
    const cur = state.styles.find((s) => s.id === state.docMeta.style_id);
    $("footer-style-name").textContent = cur ? cur.name : state.docMeta.style_id;
  }

  function renderStylesList() {
    const el = $("styles-list");
    const q = (state.styleFilterQuery || "").trim().toLowerCase();
    const tokens = q ? q.split(/\s+/) : [];
    const filtered = state.styles.filter((s) => {
      if (!tokens.length) return true;
      const hay = `${s.name || ""} ${s.id || ""} ${s.category || ""}`.toLowerCase();
      return tokens.every((t) => hay.includes(t));
    });
    const shown = q ? filtered.slice(0, 60) : filtered.slice(0, 30);

    if (!shown.length) {
      el.innerHTML =
        '<div class="empty-state compact">No matching built-in style — search the 10,000+ CSL repository below.</div>';
      return;
    }

    el.innerHTML = shown
      .map((s) => {
        const active = s.id === state.docMeta.style_id;
        return `
          <div class="style-card ${active ? "active" : ""}" data-style="${escapeHtml(s.id)}">
            <div class="style-head">
              <span class="style-name">${escapeHtml(s.name)}</span>
              <span class="style-badge">${escapeHtml(s.category)}</span>
            </div>
            <div class="style-example">In-text: ${escapeHtml(s.example_intext)}</div>
            <div class="style-bib-ex">${escapeHtml(s.example_bib)}</div>
          </div>
        `;
      })
      .join("");

    el.querySelectorAll(".style-card").forEach((card) => {
      card.addEventListener("click", async () => {
        const sid = card.dataset.style;
        if (!sid) return;
        state.docMeta.style_id = sid;
        renderStylesList();
        updateFooterStyleName();
        try {
          await syncAndFormatDocument();
          await returnFocusToDocument();
        } catch (err) {
          showToast("Style update failed: " + err.message, "error");
        }
      });
    });
  }

  async function searchOnlineCslCatalog() {
    const inp = $("catalog-search-input");
    const box = $("catalog-results");
    if (!inp || !box) return;
    if (state.demoMode) {
      showToast("Connect IterLit Desktop to install additional CSL styles");
      return;
    }
    const q = inp.value.trim();
    if (!q) {
      box.classList.add("hidden");
      return;
    }
    box.classList.remove("hidden");
    box.innerHTML = '<div class="empty-state compact">Searching 10,000+ CSL styles…</div>';
    try {
      const data = await apiGet(`/api/word/styles/catalog?q=${encodeURIComponent(q)}&limit=25`);
      const entries = data.entries || [];
      if (!entries.length) {
        box.innerHTML = '<div class="empty-state compact">No journal styles found for that query.</div>';
        return;
      }
      box.innerHTML = entries
        .map(
          (e) => `
          <div class="catalog-row">
            <div class="catalog-row-info">
              <div class="catalog-row-title" title="${escapeHtml(e.title)}">${escapeHtml(e.title)}</div>
              <div class="catalog-row-sub">${escapeHtml(e.category)}${e.dependent ? " · journal alias" : ""}</div>
            </div>
            <button class="btn-secondary btn-sm catalog-install-btn" data-id="${escapeHtml(e.id)}">
              ${e.installed ? "Apply" : "Install"}
            </button>
          </div>
        `
        )
        .join("");

      box.querySelectorAll(".catalog-install-btn").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const sid = btn.dataset.id;
          if (!sid) return;
          btn.disabled = true;
          btn.textContent = "Installing…";
          try {
            const res = await apiPost("/api/word/styles/install", { style_id: sid });
            if (Array.isArray(res.styles)) {
              state.styles = res.styles;
            }
            const installedId = res.style?.id || sid;
            state.docMeta.style_id = installedId;
            renderStylesList();
            updateFooterStyleName();
            await syncAndFormatDocument();
            showToast(`Installed & applied ${res.style?.name || installedId}`, "success");
            btn.textContent = "Applied ✓";
          } catch (err) {
            btn.disabled = false;
            btn.textContent = "Install";
            showToast("Install failed: " + err.message, "error");
          }
        });
      });
    } catch (err) {
      box.innerHTML = `<div class="empty-state compact">Search failed: ${escapeHtml(err.message)}</div>`;
    }
  }

  function renderDocCitedList() {
    const bibEntries = state.lastFormatted?.bibliography?.entries || [];
    $("doc-count-pill").textContent = String(bibEntries.length);

    const el = $("doc-cited-list");
    if (!bibEntries.length) {
      el.innerHTML = '<div class="empty-state compact">No IterLit citations inserted yet.</div>';
      return;
    }

    // Find first clusterId containing each paper so user can jump straight to it
    const firstClusterByPaper = {};
    for (const cid of state.orderedClusterIds) {
      const cl = state.docMeta.clusters[cid];
      if (!cl) continue;
      for (const it of cl.items || []) {
        if (!firstClusterByPaper[it.paper_id]) firstClusterByPaper[it.paper_id] = cid;
      }
    }

    el.innerHTML = bibEntries
      .map((entry) => {
        const p = state.papersById[entry.paper_id];
        const cid = firstClusterByPaper[entry.paper_id] || "";
        return `
          <div class="doc-cited-row">
            <div class="doc-cited-top">
              <span class="doc-cited-num">#${entry.index} · ${escapeHtml(p ? p.short_authors : entry.paper_id)}${p && p.year ? ` (${p.year})` : ""} ${p && p.is_retracted ? `<span class="retracted-tag" title="${escapeHtml(p.retraction_note || "Retracted publication")}">RETRACTED</span>` : ""}</span>
              <div class="doc-cited-actions">
                <button class="link-btn open-lr-btn" data-pid="${escapeHtml(entry.paper_id)}" title="Open in IterLit">Open ↗</button>
                ${cid ? `<button class="link-btn jump-btn" data-cid="${escapeHtml(cid)}">Locate</button>` : ""}
              </div>
            </div>
            <div class="doc-cited-title">${escapeHtml(p ? p.title : "")}</div>
            <div class="doc-cited-meta">${entry.html}</div>
          </div>
        `;
      })
      .join("");

    el.querySelectorAll(".open-lr-btn").forEach((btn) => {
      btn.addEventListener("click", () => void openPaperInIterLit(btn.dataset.pid));
    });
    el.querySelectorAll(".jump-btn").forEach((btn) => {
      btn.addEventListener("click", () => selectCitationInWord(btn.dataset.cid));
    });
  }

  function renderSandboxPreview() {
    if (state.inWord) return;
    const card = $("sandbox-preview-card");
    card.classList.remove("hidden");

    const docEl = $("sandbox-doc");
    const clusters = state.lastFormatted?.clusters || [];
    if (!clusters.length) {
      docEl.innerHTML =
        "Single-cell lineage tracing enables high-resolution reconstruction of developmental fate trajectories. <i>(Select one or more papers in the References tab and click Insert Citation to test!)</i>";
    } else {
      const sentences = [
        "Single-cell lineage tracing enables high-resolution reconstruction of embryonic fate decisions",
        "Spatial transcriptomics further refines how anterior–posterior patterning emerges across germ layers",
        "Combinatorial barcoding resolves clonal contributions across tissues",
        "Together, these complementary atlases clarify progenitor hierarchy during organogenesis",
      ];
      let html = "";
      clusters.forEach((fc, idx) => {
        const s = sentences[idx % sentences.length];
        html += `${s} <span class="sandbox-cite" data-cid="${escapeHtml(fc.cluster_id)}" title="Click to edit citation">${fc.html}</span>. `;
      });
      docEl.innerHTML = html;
      docEl.querySelectorAll(".sandbox-cite").forEach((sp) => {
        sp.addEventListener("click", () => selectCitationInWord(sp.dataset.cid));
      });
    }

    const bibWrap = $("sandbox-bib-wrap");
    const bibHtml = state.lastFormatted?.bibliography?.html || "";
    if (state.sandboxHasBib && bibHtml) {
      bibWrap.classList.remove("hidden");
      $("sandbox-bib").innerHTML = bibHtml;
    } else {
      bibWrap.classList.add("hidden");
    }
  }

  function renderAllViews() {
    updateFooterStyleName();
    renderCollectionSelect();
    renderStylesList();
    renderPapersList();
    renderDraftTray();
    renderEditBar();
    renderDocCitedList();
    renderSandboxPreview();
  }

  // ---------- Tabs ----------
  function switchTab(name) {
    document.querySelectorAll(".tab").forEach((t) => {
      t.classList.toggle("active", t.dataset.tab === name);
    });
    document.querySelectorAll(".tab-panel").forEach((p) => {
      p.classList.toggle("active", p.id === "tab-" + name);
    });
  }

  // ---------- Event Wiring ----------
  function bindEvents() {
    document.querySelectorAll(".tab").forEach((t) => {
      t.addEventListener("click", () => switchTab(t.dataset.tab));
    });

    let searchTimer = null;
    const searchInput = $("search-input");
    searchInput.addEventListener("input", () => {
      state.searchQuery = searchInput.value;
      $("btn-clear-search").classList.toggle("hidden", !state.searchQuery);
      clearTimeout(searchTimer);
      searchTimer = setTimeout(() => {
        loadPapers().catch((e) => showToast("Search error: " + e.message, "error"));
      }, 140);
    });

    $("btn-clear-search").addEventListener("click", () => {
      searchInput.value = "";
      state.searchQuery = "";
      $("btn-clear-search").classList.add("hidden");
      loadPapers().catch(() => {});
    });

    $("collection-select").addEventListener("change", (ev) => {
      state.collectionId = ev.target.value;
      loadPapers().catch(() => {});
    });

    $("btn-toggle-opts").addEventListener("click", () => {
      state.showDraftOptions = !state.showDraftOptions;
      renderDraftTray();
    });

    $("btn-toggle-edit-opts").addEventListener("click", () => {
      state.showEditOptions = !state.showEditOptions;
      renderEditBar();
    });

    // Keyboard shortcuts: Ctrl+Enter inserts/updates citation; Enter in search selects single match
    document.addEventListener("keydown", (ev) => {
      if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter") {
        if (state.editingClusterId) {
          ev.preventDefault();
          void saveEditedCitation();
        } else if (state.draftItems.length > 0) {
          ev.preventDefault();
          void insertNewCitation();
        }
      }
    });
    searchInput.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" && state.papers.length === 1) {
        ev.preventDefault();
        togglePaperSelection(state.papers[0].paper_id);
      }
    });

    $("btn-clear-selection").addEventListener("click", () => {
      state.draftItems = [];
      state.showDraftOptions = false;
      renderDraftTray();
      renderPapersList();
    });

    $("btn-insert-citation").addEventListener("click", insertNewCitation);
    $("btn-save-edit").addEventListener("click", saveEditedCitation);
    $("btn-delete-cluster").addEventListener("click", deleteEditedCitation);
    $("btn-cancel-edit").addEventListener("click", () => {
      state.editingClusterId = null;
      state.editingItems = [];
      state.showEditOptions = false;
      renderEditBar();
      renderPapersList();
    });

    $("btn-insert-bib").addEventListener("click", insertOrUpdateBibliography);
    const styleSearchEl = $("style-search-input");
    if (styleSearchEl) {
      styleSearchEl.addEventListener("input", () => {
        state.styleFilterQuery = styleSearchEl.value;
        renderStylesList();
      });
    }
    const catBtn = $("btn-search-catalog");
    if (catBtn) {
      catBtn.addEventListener("click", () => void searchOnlineCslCatalog());
    }
    const catInp = $("catalog-search-input");
    if (catInp) {
      catInp.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter") {
          ev.preventDefault();
          void searchOnlineCslCatalog();
        }
      });
    }
    $("btn-reformat-all").addEventListener("click", async () => {
      try {
        await syncAndFormatDocument();
        await returnFocusToDocument();
      } catch (e) {
        showToast("Refresh failed: " + e.message, "error");
      }
    });
    $("btn-refresh-doc").addEventListener("click", async () => {
      if (state.demoMode || !state.styles.length) {
        const connected = await connectToDesktop({ silentIfOffline: true });
        if (connected) {
          showToast("Connected to local IterLit library", "success");
          await returnFocusToDocument();
          return;
        }
      }
      await loadPapers().catch(() => {});
      try {
        await syncAndFormatDocument();
        await returnFocusToDocument();
      } catch (e) {
        showToast("Refresh failed: " + e.message, "error");
      }
    });

    const reconnectBtn = $("btn-reconnect-desktop");
    if (reconnectBtn) {
      reconnectBtn.addEventListener("click", async () => {
        const ok = await connectToDesktop({ silentIfOffline: false });
        if (ok) {
          showToast("Switched to your local IterLit library!", "success");
        }
      });
    }

    $("btn-copy-bib").addEventListener("click", async () => {
      const txt = state.lastFormatted?.bibliography?.text || "";
      if (!txt) {
        showToast("No citations to copy yet");
        return;
      }
      try {
        await navigator.clipboard.writeText(txt);
        showToast("Bibliography copied to clipboard", "success");
      } catch {
        showToast("Clipboard unavailable — use Insert Bibliography", "error");
      }
    });

    $("btn-scan-legacy").addEventListener("click", () => scanLegacyCitations(false));
    $("btn-sandbox-reset").addEventListener("click", () => {
      state.docMeta.clusters = {};
      state.orderedClusterIds = [];
      state.sandboxHasBib = false;
      state.lastFormatted = null;
      renderAllViews();
    });
  }

  function subscribeToDesktopEvents() {
    if (activeEventSource) {
      try {
        activeEventSource.close();
      } catch {
        // ignore
      }
      activeEventSource = null;
    }
    if (state.demoMode) return;
    try {
      const es = new EventSource(apiBase + "/api/events");
      es.onmessage = (evt) => {
        try {
          const data = JSON.parse(evt.data);
          if (data.type === "library_changed") {
            loadPapers().catch(() => {});
          }
        } catch {
          // ignore
        }
      };
      activeEventSource = es;
    } catch {
      // non-fatal
    }
  }

  async function activateDemoMode() {
    state.demoMode = true;
    state.collectionId = "";
    state.searchQuery = "";
    $("search-input").value = "";
    $("btn-clear-search").classList.add("hidden");
    $("demo-banner").classList.remove("hidden");
    setStatus(state.inWord ? "Demo Library (Sample Papers)" : "Demo Mode (Browser Preview)", "ok");
    await Promise.all([loadStyles(), loadPapers()]);
    if (state.inWord) {
      await Word.run(async (context) => {
        await loadDocMetaFromWord(context);
      });
      await syncAndFormatDocument({ quiet: true });
    } else {
      renderAllViews();
    }
  }

  function renderOfflineFirstRunCard(errMsg) {
    setStatus("Desktop app not connected", "err");
    $("demo-banner").classList.add("hidden");
    $("papers-list").innerHTML = `
      <div class="fre-card">
        <h3 class="fre-title">Welcome to IterLit Cite</h3>
        <p class="fre-desc">
          Insert citations and auto-formatted bibliographies across <strong>80+ built-in CSL styles</strong>
          (Nature, Cell, Science, PNAS, Development, eLife, PLOS, APA 7, Chicago, ACS, Lancet, and 10,000+ installable journal styles).
        </p>
        <p class="fre-desc">
          <strong>IterLit Desktop</strong> was not detected on this computer. Launch IterLit to
          connect your personal library, or explore right now with the built-in sample papers:
        </p>
        <div class="fre-actions">
          <button id="btn-start-demo" class="btn-primary">Try Built-in Demo Library</button>
          <button id="btn-retry-local" class="btn-secondary">Retry Local Connection</button>
        </div>
        <div class="fre-foot">
          <a href="support.html" target="_blank" rel="noopener noreferrer">Setup &amp; Support</a>
          <a href="privacy.html" target="_blank" rel="noopener noreferrer">Privacy Policy</a>
        </div>
        ${
          errMsg
            ? `<div style="margin-top:8px;font-size:10.5px;color:var(--text-muted);opacity:0.8;">Details: ${escapeHtml(errMsg)}</div>`
            : ""
        }
      </div>
    `;
    const demoBtn = $("btn-start-demo");
    if (demoBtn) {
      demoBtn.addEventListener("click", () => {
        activateDemoMode().catch((e) => showToast("Demo error: " + e.message, "error"));
      });
    }
    const retryBtn = $("btn-retry-local");
    if (retryBtn) {
      retryBtn.addEventListener("click", () => {
        void connectToDesktop({ silentIfOffline: false });
      });
    }
  }

  let wordSelectionHandlerBound = false;
  function bindWordSelectionHandlerOnce() {
    if (!state.inWord || wordSelectionHandlerBound) return;
    wordSelectionHandlerBound = true;
    try {
      Office.context.document.addHandlerAsync(
        Office.EventType.DocumentSelectionChanged,
        () => {
          detectCursorCitation();
        }
      );
    } catch {
      // Non-fatal on hosts without selection event
    }
  }

  async function connectToDesktop(options = {}) {
    const { silentIfOffline = false } = options;
    setStatus("Connecting to IterLit…");
    const foundBase = await discoverLocalApiBase();
    if (!foundBase) {
      if (state.demoMode) {
        setStatus(state.inWord ? "Demo Library (Sample Papers)" : "Demo Mode (Browser Preview)", "ok");
        if (!silentIfOffline) {
          showToast("IterLit Desktop not detected — staying in Demo Mode");
        }
      } else if (!silentIfOffline) {
        renderOfflineFirstRunCard("Could not reach local IterLit on localhost:8443 or 127.0.0.1:8000");
      }
      return false;
    }

    apiBase = foundBase;
    state.demoMode = false;
    $("demo-banner").classList.add("hidden");
    await Promise.all([loadStyles(), loadPapers()]);
    setStatus(state.inWord ? "Connected to IterLit" : "Connected (Browser Preview)", "ok");
    subscribeToDesktopEvents();

    if (state.inWord) {
      await Word.run(async (context) => {
        await loadDocMetaFromWord(context);
      });
      await syncAndFormatDocument({ quiet: true });
      bindWordSelectionHandlerOnce();
    } else {
      renderAllViews();
    }
    return true;
  }

  // ---------- Boot ----------
  async function boot(inWord) {
    state.inWord = inWord;
    bindEvents();

    if (!inWord) {
      $("preview-banner").classList.remove("hidden");
    }

    if (FORCE_DEMO_MODE) {
      await activateDemoMode();
      bindWordSelectionHandlerOnce();
      return;
    }

    try {
      const ok = await connectToDesktop({ silentIfOffline: true });
      if (!ok) {
        renderOfflineFirstRunCard("");
        bindWordSelectionHandlerOnce();
      }
    } catch (err) {
      renderOfflineFirstRunCard(err instanceof Error ? err.message : String(err));
      bindWordSelectionHandlerOnce();
    }
  }

  // Wait briefly for Office.js if loaded inside Word; fall back cleanly to Browser Preview Mode
  let booted = false;
  function startOnce(inWord) {
    if (booted) return;
    booted = true;
    boot(inWord);
  }

  window.addEventListener("DOMContentLoaded", () => {
    const checkOffice = () => {
      if (typeof window.Office !== "undefined" && typeof window.Office.onReady === "function") {
        window.Office.onReady((info) => {
          const isWord =
            !!info &&
            (info.host === window.Office.HostType.Word ||
              String(info.host || "").toLowerCase() === "word");
          startOnce(isWord);
        });
        // Fallback timeout in case Office.js script loaded in a regular browser outside Word
        setTimeout(() => startOnce(false), 1600);
      } else {
        setTimeout(() => {
          if (typeof window.Office !== "undefined" && typeof window.Office.onReady === "function") {
            checkOffice();
          } else {
            startOnce(false);
          }
        }, 700);
      }
    };
    checkOffice();
  });
})();
