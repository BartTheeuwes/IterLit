<p align="center">
  <img src="assets/logo.svg" alt="IterLit Logo" width="96" height="96" />
</p>

<h1 align="center">IterLit</h1>

<p align="center">
  <strong>Fast, local-first academic PDF reader, figure &amp; panel analyzer, citation graph, and reference manager — built in pure Rust.</strong>
</p>

---

## Highlights

- **Native GPU PDF Reader** (`eframe`/`egui` + `wgpu` + `PDFium`): Multi-tab & split-screen reading, crisp HiDPI rendering, hue-preserving Dark PDF mode (keeps plots & fluorescence colors true), char/word drag selection, full-document search, and non-destructive bioRxiv/medRxiv preprint banner stripping.
- **Interactive Figure & Panel Intelligence**: Automatically detects figures, sub-panels, and in-text figure mentions so hovering any `"Fig. 2b"` pops up an instant interactive HoverCard. Supports local CPU ONNX detection (`figpanel_yolov12` + `medpmc_yolov10` + PP-OCRv4) plus optional OpenAI Vision refinement.
- **Citation Network Graph & Notes Hub**: Interactive OpenAlex citation timeline & force-directed cluster graph, named 6-color highlights, text-anchored & figure-panel notes, Markdown digest export, and annotated PDF export.
- **Native Microsoft Word Add-in (`IterLit Cite`)**: Insert single or multi-paper citations, switch between **11 journal styles** (*Nature, Cell, Science, PNAS, Development, eLife, PLOS, APA 7, Vancouver, Harvard, IEEE*) in one click, auto-update bibliographies, and convert legacy Mendeley/Zotero Word citations.
- **Browser Extension (`IterLit Web Clipper`)**: One-click saving of papers, open-access PDFs, and supplementary files from Chrome, Edge, Brave, or Firefox directly into your local library — with live tab badges (`✓` / `↓`) and batch multi-tab import.
- **100% Local-First & Private**: Your SQLite library, PDFs, notes, and optional OpenAI key stay on your own computer. Includes automatic rolling backups and a conflict-free Sync-Ready Folder for OneDrive / Google Drive / Syncthing.

---

## Quick Start (Download & Run)

### 1. Desktop App (Windows)
1. Download **`IterLit-Windows-x64.zip`** from the [Releases](../../releases) page.
2. Unzip it anywhere (e.g. `Documents\IterLit`) and double-click **`iterlit.exe`** (or run `Launch IterLit.ps1`).
3. *(Optional)* For offline local neural figure-panel detection & OCR, also download **`IterLit-AI-Models.zip`** from the same Release and unzip its `data/models/` folder inside your `IterLit` folder.

### 2. Native Microsoft Word Add-in (`IterLit Cite`)
- **Desktop Word (Windows & macOS — 1 Click, No Admin Required):**
  1. Close Microsoft Word.
  2. Open IterLit → **Settings** (`Ctrl+,`) → scroll to **Microsoft Word Add-in (IterLit Cite)** → click **Set Up Word Add-in (One-Click)**.
  3. Click **Yes** if Windows asks to trust the local `localhost` HTTPS certificate.
  4. Open Microsoft Word — **IterLit Cite** appears natively on your **References** and **Home** tabs!
- **Word for the Web / Managed Microsoft 365 Accounts:**
  - Upload `manifest.production.xml` (from Releases or the project's GitHub Pages site) under **Home → Add-ins → More Add-ins → My Add-ins → Upload My Add-in**, or install **IterLit Cite** from Microsoft AppSource once published.

### 3. Browser Extension (`IterLit Web Clipper`)
- **From Browser Stores** *(once published — see `SHARING_GUIDE.md`)*: Install **IterLit Web Clipper** in one click from the Chrome Web Store, Microsoft Edge Add-ons, or Firefox Add-ons.
- **Manual Install from Releases (takes 20 seconds):**
  1. Download and unzip **`iterlit-extension-chrome.zip`** (or use the `browser_extension/` folder included with IterLit).
  2. Open `chrome://extensions` (or `edge://extensions` / `brave://extensions`) and toggle **Developer mode** ON.
  3. Click **Load unpacked** and pick the unzipped folder.

---

## Migrating Your Library from Zotero, Mendeley, or EndNote

IterLit imports both your **references** AND your **local PDFs — including embedded highlights & sticky notes**! Click **Import** in the left sidebar of IterLit:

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

## Building from Source

### Prerequisites
- [Rust](https://rustup.rs/) stable toolchain (Edition 2024)
- Prebuilt [PDFium](https://github.com/bblanchon/pdfium-binaries/releases) shared library placed in `bin/` (`pdfium.dll` on Windows, `libpdfium.dylib` on macOS, `libpdfium.so` on Linux)
- *(Optional)* [ONNX Runtime](https://github.com/microsoft/onnxruntime/releases) (`onnxruntime.dll`) in `bin/` and ONNX models in `data/models/`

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

MIT — see [LICENSE](LICENSE).
