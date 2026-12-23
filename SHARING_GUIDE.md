# IterLit — Simple Sharing & Publishing Guide

Everything in this repository is pre-configured (GitHub Actions CI, automated Windows release builds, automated GitHub Pages hosting for the Word Add-in, one-click native Word setup, and store-ready Chrome/Edge/Firefox extension ZIPs).

Follow these short steps in order — no extra coding required!

---

## Step 1 — Push Your Code to GitHub (2 minutes)

Your personal data (`data/`, `pdfs/`, `bin/`, TLS keys, `.cargo/config.toml`) is already excluded in `.gitignore`, so **none of your private papers, database, or API keys will be uploaded**.

1. Go to [github.com/new](https://github.com/new), name the repository **`IterLit`**, choose **Public** (or Private), and click **Create repository** *(do NOT check "Add a README" or ".gitignore" — they already exist here)*.
2. Open PowerShell inside this project folder and run:

```powershell
# (One-time, if git asks who you are)
git config user.name "Your Name"
git config user.email "you@example.com"

git add .
git commit -m "Initial public release of IterLit"
git remote add origin https://github.com/<YOUR_GITHUB_USERNAME>/IterLit.git
git push -u origin main
```

---

## Step 2 — Turn On Free Word Add-in Hosting via GitHub Pages (30 seconds)

This automatically hosts the HTTPS Microsoft Word Add-in (`taskpane.html`, `privacy.html`, `support.html`, and `manifest.production.xml`) at `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/` for free!

1. In your GitHub repo, go to **Settings → Pages**.
2. Under **Build and deployment → Source**, choose **GitHub Actions**.
3. Go to the **Actions** tab → click **Deploy Word Add-in (GitHub Pages)** → click **Run workflow** (it also runs automatically on every future push to `word_addin/`).
4. Within ~1 minute, your live Word Add-in site is online at:
   `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/`

---

## Step 3 — One-Time Upload of Offline AI Panel Detection Models (`models-v1`, 1 minute)

Automatic multi-panel figure detection is a core feature of IterLit, and the 4 ONNX models (`figpanel_yolov12`, `medpmc_yolov10`, `PP-OCRv4` det/rec, ~100 MB zipped) are too large to commit directly to git history. Upload them **once** to a permanent **`models-v1`** GitHub Release (free, unlimited CDN bandwidth, up to 2 GB/asset):

1. Build the standalone models archive locally (already created if you have `dist/IterLit-AI-Models.zip`):
   ```powershell
   python scripts/package_release.py --skip-app
   ```
2. On GitHub, open **Releases → Draft a new release**:
   - **Tag:** `models-v1` (create new tag on `main`)
   - **Title:** `Offline AI Panel Detection Models (v1)`
   - **Attach file:** drag and drop **`dist/IterLit-AI-Models.zip`**
   - Click **Publish release** *(you can check "Set as pre-release" or leave "Set as the latest release" unchecked so app releases stay at the top)*.

Once `models-v1` is published, **every future `v*` release automatically downloads and bundles all 4 models inside both `IterLit-Setup-x64.exe` and `IterLit-Windows-x64.zip`**, and source/macOS/Linux builds automatically download them on first launch!

---

## Step 4 — Publish an All-in-One Downloadable GitHub Release (1 minute)

Create and push a version tag so GitHub Actions automatically builds and attaches **`IterLit-Setup-x64.exe`** (recommended 1-click Windows installer), **`IterLit-Windows-x64.zip`** (all-in-one portable ZIP — both include `iterlit.exe`, `pdfium.dll`, `onnxruntime.dll`, all 4 AI panel-detection models, `IterLit.dotm`, and the browser extension), `iterlit-extension-chrome.zip`, `iterlit-extension-firefox.zip`, and `manifest.production.xml`:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

Wait ~5–8 minutes for the **Release IterLit** workflow in the GitHub **Actions** tab to turn green, then check your repo's **Releases** page!

---

## Step 5 — Make the Word Plugin Natively Available in Word

You now have **two ways** other people use IterLit in Word (both share the exact same `.docx` citation format):

### A. Global Word Plugin (`IterLit.dotm`) — Recommended & Instant (Works on University/Work Accounts!)
Just like Zotero (`Zotero.dotm`), anyone who downloads IterLit simply opens **Settings (`Ctrl+,`) → Microsoft Word Integration → Click "Install Global Word Plugin"**:
- Installs `IterLit.dotm` into Word's `STARTUP` folder (`%APPDATA%\Microsoft\Word\STARTUP` on Windows, Word `Startup` folder on macOS) — zero Microsoft Store, zero business account, zero Admin rights, and zero HTTPS certificates.
- Adds a permanent **IterLit** tab right next to **References** across **every** document (both new and existing `.docx` files), including on university/work Microsoft 365 accounts.
- Clicking **Remove Word Plugin** in the same Settings panel deletes `IterLit.dotm` cleanly in one click if anyone wants it gone.

### B. Optional: Word Online / IT-Managed Web Add-in (`manifest.production.xml`)
Your hosted Office.js web add-in manifest is live at `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/manifest.production.xml`:
- **Word for the Web:** Users can upload `manifest.production.xml` under **Home → Add-ins → More Add-ins → My Add-ins → Upload My Add-in**.
- **Lab / University IT Deployment:** An IT admin can upload `manifest.production.xml` once in **Microsoft 365 Admin Center → Settings → Integrated apps** to push the side-panel add-in to an entire lab or institution without Microsoft AppSource.

---

## Step 6 — Make the Web Extension 1-Click Downloadable

Run `python scripts/package_extension.py` locally (or grab the ZIPs from your GitHub Release):
- `dist/iterlit-extension-chrome.zip` — works on **Chrome, Edge, Brave, Arc, Opera, Vivaldi**
- `dist/iterlit-extension-firefox.zip` — built specifically for **Firefox**

### Publish to Stores (So Anyone Can Install in 1 Click)

| Browser Store | Fee | Upload File | Developer Portal |
| :--- | :--- | :--- | :--- |
| **Chrome Web Store** *(Chrome, Brave, Arc, Opera)* | $5 one-time | `iterlit-extension-chrome.zip` | [chrome.google.com/webstore/devconsole](https://chrome.google.com/webstore/devconsole) |
| **Microsoft Edge Add-ons** | **Free** | `iterlit-extension-chrome.zip` | [partner.microsoft.com/dashboard/microsoftedge](https://partner.microsoft.com/dashboard/microsoftedge) |
| **Firefox Add-ons (AMO)** | **Free** | `iterlit-extension-firefox.zip` | [addons.mozilla.org/developers](https://addons.mozilla.org/developers/) |

#### Ready-to-Paste Store Listing Copy

- **Short Description:**
  > Save academic papers, open-access PDFs, and supplementary files directly into your local IterLit reference manager with live library badges.

- **Privacy Policy URL:**
  > `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/privacy.html`

- **Permission Justification (required by Chrome / Edge / Firefox reviewers):**
  - **`activeTab` & `tabs`**: Detects when the user views a scholarly article or PDF tab so IterLit Web Clipper can show whether the paper is already in the user's local library (`✓` / `↓` badge) and support saving multiple open article tabs at once.
  - **`scripting`**: Extracts bibliographic metadata (DOI, title, authors, journal, PDF links, and supplementary file links) from the active publisher page DOM when the user opens the popup or visits a paper page.
  - **`storage` & `alarms`**: Saves the user's local bridge URL preference (`http://127.0.0.1:8000`) and queues clips locally if the IterLit desktop app is temporarily closed, syncing them automatically once it reopens.
  - **Host permissions (`http://*/*`, `https://*/*`, `http://127.0.0.1:8000/*`)**: Academic papers are hosted across thousands of independent university repositories, journal publishers, and institutional EZproxy domains, so broad host access is required to read citation metadata and download PDFs the user already has institutional access to. All data is sent **exclusively** to the user's own local IterLit app on `127.0.0.1:8000` — zero data is ever transmitted to external servers.

*(Note: Even before store approval, anyone can immediately download `iterlit-extension-chrome.zip` from your GitHub Releases page and load it in 20 seconds via `chrome://extensions` → Developer Mode → Load unpacked!)*
