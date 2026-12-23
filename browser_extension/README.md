# IterLit Web Clipper (Browser Extension)

Save academic papers, open-access and institutional PDFs, and supplementary files directly from your browser into your local **IterLit** library.

This extension is **completely optional**—IterLit works standalone without it, and you can enable or disable `/api/clipper/*` integration at any time under **IterLit → Library → Settings**.

## What It Does
- **Live toolbar icon status**: displays a green **`✓`** badge on papers already downloaded in your Library and an amber **`↓`** badge on papers in your Library still missing a PDF—before you even click the extension.
- **This Tab & All Open Tabs batch mode**: clip the active paper or switch to **All Open Tabs** to select and batch-download multiple open academic tabs (including supplementary PDFs) in the background.
- **Companion article lookup from PDF tabs**: when clipping directly from a PDF viewer tab, the extension automatically retrieves full bibliographic metadata and supplementary PDFs from the companion article tab, recent session cache, or publisher article page.
- **Automatic background-tab PDF resolution**: if a publisher redirects PDF links through an HTML/JS viewer (such as ScienceDirect `pdfft`), the extension quietly opens the PDF link in a background tab to resolve the final PDF URL and closes the temporary tab automatically (stopping and leaving the tab open for you if institutional sign-in or human verification is required).
- **Offline queueing**: if IterLit is closed, queued clips sync automatically as soon as IterLit launches.
- **Automatic Library matching**: detects if a paper is already in your Library without a PDF and attaches the PDF directly without creating duplicates.

---

## How to Install

### Google Chrome
1. Open **`chrome://extensions`** in Chrome.
2. Turn on **Developer mode** (top-right toggle).
3. Click **Load unpacked** and select this `browser_extension` folder.
4. Click the puzzle-piece icon in the toolbar and pin **IterLit Web Clipper**.

### Microsoft Edge
1. Open **`edge://extensions`** in Edge.
2. Turn on **Developer mode** (left sidebar toggle).
3. Click **Load unpacked** and select this `browser_extension` folder.
4. Click the extensions icon in the toolbar and show **IterLit Web Clipper** on the toolbar.

### Brave
1. Open **`brave://extensions`** in Brave.
2. Turn on **Developer mode** (top-right toggle).
3. Click **Load unpacked** and select this `browser_extension` folder.
4. Pin **IterLit Web Clipper** to your toolbar.

### Mozilla Firefox
1. Open **`about:debugging#/runtime/this-firefox`** in Firefox.
2. Click **Load Temporary Add-on…**.
3. Select the `manifest.json` file inside this `browser_extension` folder.
4. Pin **IterLit Web Clipper** from the extensions menu. *(Note: temporary add-ons in Firefox remain loaded until Firefox restarts unless installed as a signed `.xpi`.)*

---

## Usage
1. Launch the **IterLit** desktop app (listening locally on `http://127.0.0.1:8000` by default).
2. Visit any academic article or PDF page and click the **IterLit Web Clipper** icon in your toolbar.
3. Click **Save to IterLit** (or click **Open IterLit** to bring the native IterLit window to the front).
