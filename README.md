<p align="center">
  <img src="assets/logo.svg" alt="IterLit Logo" width="96" height="96" />
</p>

<h1 align="center">IterLit</h1>

<p align="center">
  <strong>Read scientific papers without page-flipping — interactive figure &amp; acronym HoverCards, true-color Dark PDF mode, citation graphs, and native Microsoft Word citing.</strong>
</p>

<p align="center">
  <a href="#read-papers-without-constant-page-flipping">Features</a> •
  <a href="#cite-directly-in-microsoft-word-iterlit-cite">Word Add-in</a> •
  <a href="#save-papers--supplements-from-any-browser-iterlit-web-clipper">Web Clipper</a> •
  <a href="#quick-start-download--run">Quick Start</a> •
  <a href="#migrating-your-library-from-zotero-mendeley-or-endnote">Migration</a> •
  <a href="#under-the-hood--building-from-source">Under the Hood</a> •
  <a href="https://github.com/barttheeuwes/IterLit/releases">Releases</a>
</p>

---

## Read Papers Without Constant Page-Flipping

Hover `"Fig. 2a, b"` in the text to preview those exact panels inline, hover a panel on a figure to read every sentence in the paper that discusses it, or hover unfamiliar abbreviations to see their definition immediately.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/05-hovercard-figure.jpg" alt="Text-to-Figure HoverCard" width="100%" />
      <br /><br />
      <b>Text → Figure HoverCard</b><br />
      <sub>Hover <code>(Fig. 2a, b)</code> in the running text to pop up those exact cropped panels inline, complete with <b>Note</b>, <b>Full</b>, <b>Pin</b>, <b>Refine</b>, caption, and page-jump controls.</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/06-hovercard-panel-mentions.jpg" alt="Reverse Figure-to-Text HoverCard" width="100%" />
      <br /><br />
      <b>Figure → Text Panel Mentions</b><br />
      <sub>Hover <b>Panel c</b> directly on a figure to see every in-text sentence discussing <code>Fig. 1c</code> alongside its expandable caption.</sub>
    </td>
  </tr>
</table>

<table>
  <tr>
    <td width="450" align="center" valign="middle">
      <img src="docs/screenshots/07-hovercard-acronym.png" alt="Instant Acronym HoverCard" width="430" />
    </td>
    <td valign="middle">
      <b>Instant Acronym Definitions</b>
      <br /><br />
      Hover any acronym like <code>ExEM</code> anywhere in the paper to see its definition (<em>extraembryonic mesoderm</em>) and jump straight back to the page where it was first defined.
    </td>
  </tr>
</table>

---

## Dark Mode That Doesn't Ruin Scientific Figures

True-color **Dark PDF** mode darkens dense paper pages for comfortable reading while keeping UMAPs, microscopy images, schematics, and heatmaps accurate — paired with a docked **Figures & In-Text Excerpts** inspector covering both main and supplementary PDFs.

<p align="center">
  <img src="docs/screenshots/08-dark-reader-inspector.jpg" alt="Dark Mode and True-Color Dark PDF Reader with Figures Inspector" width="100%" />
  <br />
  <em>Hue-preserving <b>Dark PDF</b> reading alongside the Figures Inspector with panel filters (<code>Full</code>, <code>A</code>–<code>H</code>), zoom, captions, and section-grouped <b>In-Text Excerpts</b>.</em>
</p>

<table>
  <tr>
    <td width="280" align="center" valign="middle">
      <img src="docs/screenshots/09-supplementary-figures.png" alt="Unified Main and Supplementary Figure Dropdown" width="250" />
    </td>
    <td valign="middle">
      <b>Linked Supplementary Figures in One Dropdown</b>
      <br /><br />
      Attach a paper's supplementary PDF (<code>+Supp</code>) and switch seamlessly between main figures (<code>Fig. 2–4</code>) and supplementary figures (<code>Supplementary Fig. 1–4</code>) without juggling a second PDF window.
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/screenshots/16-panel-refinement-editor.jpg" alt="Interactive Panel Refinement Editor" width="100%" />
  <br />
  <em><b>Interactive Panel Refinement Editor</b> — If automatic panel detection ever misplaces a boundary (even on dense 9-panel supplementary figures), drag handles to resize, redraw (<code>Shift+drag</code>), add or remove panels, or click <b>AI Refine</b> in seconds.</em>
</p>

---

## Discover Key Unread Papers with an Interactive Citation Graph

Spot the foundational papers your library relies on and the newest follow-up studies building on it — or double-click any node to map a single paper's citation neighborhood.

<p align="center">
  <img src="docs/screenshots/02-graph-timeline.jpg" alt="Citation Graph Key Unread Timeline" width="100%" />
  <br />
  <em><b>Key Unread Timeline (1990–2026)</b> — Maps your <b>Library</b> alongside <b>Foundational</b> and <b>Follow-up</b> unread papers, ranked in the Citation Explorer for one-click <code>+ Add</code>.</em>
</p>

<p align="center">
  <img src="docs/screenshots/03-graph-force.jpg" alt="Citation Graph Force Cluster Layout" width="100%" />
  <br />
  <em><b>Force-Directed Cluster View</b> — Reveals citation communities and thematic sub-fields surrounding your reading list.</em>
</p>

<p align="center">
  <img src="docs/screenshots/04-graph-ego.jpg" alt="Single-Paper Ego Citation Timeline" width="100%" />
  <br />
  <em><b>Single-Paper Ego Timeline</b> — Pivot around any paper (even unread external works) to inspect its prior references and forward citing papers with rich hover tooltips.</em>
</p>

---

## Clean Highlights, Text-Anchored Comments & Library Workspace

Annotate papers with color-coded highlights and text-anchored inline comments, and organize your entire reading list in a fast, multi-tab library that stays 100% local on your computer with automatic backups and cloud-folder sync support.

<p align="center">
  <img src="docs/screenshots/10-highlights-comments.jpg" alt="Color-Coded Highlights and Text-Anchored Comments" width="800" />
  <br />
  <em>Color-coded highlights and text-anchored comments with hoverable quote cards, synced to the Notes Hub and exportable as Markdown digests or annotated PDFs.</em>
</p>

<p align="center">
  <img src="docs/screenshots/01-library.jpg" alt="IterLit Multi-Tab Library Workspace" width="100%" />
  <br />
  <em>Multi-tab library workspace with automatic metadata verification, <code>+Supp</code> pills, collections &amp; tags, and a live Details &amp; Files inspector.</em>
</p>

---

## Cite Directly in Microsoft Word (`IterLit Cite`)

Insert single or multi-paper citations inside Microsoft Word (Windows, macOS, or Word for the Web), switch between **11 journal styles** in one click, and convert legacy Mendeley or Zotero Word citations.

<table>
  <tr>
    <td width="33%" align="center" valign="top">
      <img src="docs/screenshots/11-word-references.png" alt="IterLit Cite References Tab" width="100%" />
      <br /><br />
      <b>References</b><br />
      <sub>Search by title, author, year, DOI, or full PDF text with live <code>Cited #1</code> / <code>Cited #2</code> tracking.</sub>
    </td>
    <td width="33%" align="center" valign="top">
      <img src="docs/screenshots/12-word-styles.png" alt="IterLit Cite Style and Bibliography Tab" width="100%" />
      <br /><br />
      <b>Style &amp; Bibliography</b><br />
      <sub>One-click bibliography sync and <b>11 journal presets</b> (<em>Nature, Cell, Science, PNAS, Development, eLife, PLOS, APA 7, Vancouver, Harvard, IEEE</em>).</sub>
    </td>
    <td width="33%" align="center" valign="top">
      <img src="docs/screenshots/13-word-document.png" alt="IterLit Cite Document Tab and Legacy Migration" width="100%" />
      <br /><br />
      <b>Document &amp; Migration</b><br />
      <sub>Track cited works with <code>Open ↗</code> / <code>Locate</code> / <code>Copy Plain Bib</code> and convert legacy Mendeley &amp; Zotero citations.</sub>
    </td>
  </tr>
</table>

---

## Save Papers & Supplements from Any Browser (`IterLit Web Clipper`)

Clip papers, open-access PDFs, and companion supplementary files from Chrome, Edge, Brave, or Firefox in one click — or batch-save every open paper tab at once.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/14-extension-single-tab.png" alt="IterLit Web Clipper Single-Tab Capture" width="380" />
      <br /><br />
      <b>Single-Tab Capture</b><br />
      <sub>Automatically detects companion supplementary PDFs (<code>SUPP</code>) to attach directly to the parent paper, alongside collection and tag assignment.</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/15-extension-all-tabs.png" alt="IterLit Web Clipper All Open Tabs Batch Importer" width="380" />
      <br /><br />
      <b>All Open Tabs Batch Importer</b><br />
      <sub>Scans every open research tab at once, flags detected papers and supplements (<code>1 supp</code>, <code>2 supps</code>), and saves the whole batch in one click.</sub>
    </td>
  </tr>
</table>

---

## Quick Start (Download & Run)

### 1. Desktop App (Windows — All-in-One, Includes AI Panel Detection Models)
- **One-Click Installer (Recommended):**
  1. Download **`IterLit-Setup-x64.exe`** from the [Releases](https://github.com/barttheeuwes/IterLit/releases) page (`github.com/barttheeuwes/IterLit`).
  2. Double-click to install (no administrator rights required). Everything is bundled out of the box: **IterLit**, PDFium, ONNX Runtime, **all 4 offline AI figure-panel detection & OCR models**, the Global Word Plugin (`IterLit.dotm`), and the Browser Extension.
- **Portable ZIP (No Installer Needed):**
  1. Download **`IterLit-Windows-x64.zip`** from the same [Releases](https://github.com/barttheeuwes/IterLit/releases) page.
  2. Unzip anywhere (e.g. `Documents\IterLit`) and double-click **`iterlit.exe`** (or run `Launch IterLit.ps1`). All offline panel-detection models are included inside.
- **Building from Source / macOS / Linux:**
  - If `data/models/` is not present locally, IterLit automatically downloads and verifies the ~100 MB offline panel-detection models in the background on first launch (you can also download or import a local `IterLit-AI-Models.zip` anytime under **Settings → Offline Figure Panel Detection Models**).

### 2. Native Microsoft Word Plugin (`IterLit`)
- **Global Word Plugin (Recommended — Windows & macOS, Works on University/Work Accounts):**
  1. Close Microsoft Word.
  2. Open IterLit → **Settings** (`Ctrl+,`) → scroll to **Microsoft Word Integration** → click **Install Global Word Plugin**.
  3. Open Microsoft Word — a permanent **IterLit** tab appears right next to **References** on **every** document (new and existing), with zero Microsoft Store, admin rights, or HTTPS certificates required.
  4. Want it gone? Click **Remove Word Plugin** in the same Settings card (with Word closed) to delete `IterLit.dotm` from Word's Startup folder cleanly.
- **Optional Word Web Add-in (Word for the Web / Side-Panel Taskpane):**
  - Hosted at **[barttheeuwes.github.io/IterLit](https://barttheeuwes.github.io/IterLit/)** (or configure locally under **Optional: Word Web Add-in** in Settings). Uses the exact same `.docx` citation format, so documents work interchangeably between both!

### 3. Browser Extension (`IterLit Web Clipper`)
- **From Browser Stores** *(once published — see [SHARING_GUIDE.md](SHARING_GUIDE.md))*: Install **IterLit Web Clipper** in one click from the Chrome Web Store, Microsoft Edge Add-ons, or Firefox Add-ons.
- **Manual Install from Releases (takes 20 seconds):**
  1. Download and unzip **`iterlit-extension-chrome.zip`** from [Releases](https://github.com/barttheeuwes/IterLit/releases) (or use the `browser_extension/` folder included with IterLit).
  2. Open `chrome://extensions` (or `edge://extensions` / `brave://extensions`) and toggle **Developer mode** ON.
  3. Click **Load unpacked** and pick the unzipped folder.

---

## Migrating Your Library from Zotero, Mendeley, or EndNote

IterLit imports both your **references** AND your **local PDFs — including embedded highlights & sticky notes**. Click **Import** in the left sidebar of IterLit:

- **From Zotero:**
  1. In Zotero: **File → Export Library…** → Format: **BibTeX** (or **RIS**), and check **Export Files**.
  2. In IterLit's Import dialog, click **Choose .bib / .ris File…** and pick the exported `.bib` file.
  3. IterLit automatically finds all PDFs in the sibling `files/` folder (or pick your Zotero `storage/` folder under **Optional PDFs Folder**) and imports embedded PDF highlights & sticky notes into IterLit Notes.
- **From Mendeley:**
  1. Select your papers in Mendeley → **Export → BibTeX (`.bib`)**.
  2. Export your PDFs (with annotations!): in Mendeley Reference Manager, select papers → **Export → PDFs with annotations** into a folder (or locate your existing Mendeley Desktop PDF folder).
  3. In IterLit's Import dialog, choose your `.bib` file **and** select that folder under **Optional PDFs Folder** — IterLit automatically matches each PDF to its reference and imports embedded highlights & notes!
- **From Any Folder of PDFs (No BibTeX Needed):**
  - Click **Import Folder of PDFs…** inside the Import dialog. IterLit recursively imports every PDF, extracts embedded annotations, and fetches full metadata automatically via DOI / CrossRef / OpenAlex.

---

## Optional: OpenAI API Key for AI Figure Refinement

IterLit's local figure & panel detection works completely offline with zero API keys. If you want optional Vision AI refinement (~$0.004/figure) for complex multi-panel figures:

1. Sign in (or create an account) at [platform.openai.com](https://platform.openai.com/) *(note: an OpenAI API account is separate from a ChatGPT Plus subscription)*.
2. Go to [Billing](https://platform.openai.com/settings/organization/billing) and add a small prepaid credit (e.g., $5 covers ~1,200+ figures).
3. Go to [API keys](https://platform.openai.com/api-keys) → **Create new secret key** → copy the key starting with `sk-...`.
4. Open IterLit → **Settings (`Ctrl+,`)** → **AI Figure Panel Refinement (OpenAI)** → paste your key and click **Save Settings**. Your key is stored locally on your machine only and never synced.

---

## Under the Hood & Building from Source

IterLit is a pure-Rust, local-first desktop application designed for speed and privacy:

- **Native GPU PDF Reader** (`eframe`/`egui` + `wgpu` + `PDFium`): Multi-tab & split-screen reading, crisp HiDPI rendering, hue-preserving Dark PDF inversion, char/word drag selection, full-document search, and non-destructive bioRxiv/medRxiv preprint banner stripping.
- **Offline Neural Figure & Panel Analysis**: Runs locally on CPU via `ort` (ONNX Runtime) combining `figpanel_yolov12`, `medpmc_yolov10`, and PP-OCRv4 with layout heuristics and optional OpenAI Vision refinement.
- **Local-First Storage**: SQLite + FTS5 database with automatic rolling backups, a conflict-free Sync-Ready Folder for OneDrive / Google Drive / Syncthing, and an embedded Axum HTTP/HTTPS bridge powering the Browser Extension and Word Add-in locally.

### Prerequisites
- [Rust](https://rustup.rs/) stable toolchain (Edition 2024)
- Prebuilt [PDFium](https://github.com/bblanchon/pdfium-binaries/releases) shared library placed in `bin/` (`pdfium.dll` on Windows, `libpdfium.dylib` on macOS, `libpdfium.so` on Linux)
- [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases) (`onnxruntime.dll` / `libonnxruntime.dylib` / `libonnxruntime.so`) in `bin/` — IterLit automatically downloads the 4 offline panel-detection & OCR ONNX models into `data/models/` on first launch (or you can place them manually).

### Workspace Crates
- `crates/lit-core`: SQLite + FTS5 database, rolling backups, BibTeX/RIS & folder-matched PDF importer, CrossRef/OpenAlex/PubMed metadata verification, OA PDF/supplement downloader, 11 Word citation styles, OOXML `.docx`/`Normal.dotm` WebExtension helpers, and pure-Rust one-click Word TLS/manifest setup.
- `crates/lit-pdf`: Preemptive-priority PDFium renderer worker, hue-preserving dark-mode inversion, char/word selection & search, in-memory bioRxiv/medRxiv banner stripping, and pure-Rust `lopdf` embedded annotation import & export.
- `crates/lit-analyze`: Local CPU figure/panel/caption/OCR pipeline (`ort` ONNX Runtime + heuristics), optional OpenAI Vision refinement, citation/acronym linker, and SQLite-cached OpenAlex citation graph.
- `crates/lit-bridge`: Embedded Axum HTTP (`127.0.0.1:8000`) & `rustls` HTTPS (`:8443`) bridge with CORS + Private Network Access headers serving the Browser Extension, Word Add-in, and SSE live-refresh stream.
- `crates/lit-app`: Native GPU `eframe`/`egui` + `wgpu` desktop UI.

### Build & Test
```bash
cargo test --workspace --exclude lit-app
cargo build --release --bin iterlit
```

---

## License

Copyright © 2026 **Bart Theeuwes**.

IterLit is free and open-source software licensed under the **GNU Affero General Public License v3.0 (`AGPL-3.0-only`)** — see [LICENSE](LICENSE).

- Everyone (individuals, students, academic labs, and commercial organizations) is free to download, use, and modify IterLit.
- Anyone who distributes modified versions or runs a modified version as a network service must release their complete source code under the same AGPLv3 license — preventing closed-source commercial forks.
