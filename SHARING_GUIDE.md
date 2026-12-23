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

## Step 3 — Publish a Downloadable GitHub Release (1 minute)

Create and push a version tag so GitHub Actions automatically builds and attaches `IterLit-Windows-x64.zip` (with `iterlit.exe`, `pdfium.dll`, `onnxruntime.dll`, Word add-in, and extension), `iterlit-extension-chrome.zip`, `iterlit-extension-firefox.zip`, and `manifest.production.xml`:

```powershell
git tag v0.1.0
git push origin v0.1.0
```

Wait ~5–8 minutes for the **Release IterLit** workflow in the GitHub **Actions** tab to turn green, then check your repo's **Releases** page!

*(Optional — AI Figure Models)*: If you want other users to have the exact same local offline neural figure/panel models (`data/models/*.onnx`, ~114 MB), run `python scripts/package_release.py --skip-app` locally to produce `dist/IterLit-AI-Models.zip`, then edit your GitHub Release and drag-and-drop `dist/IterLit-AI-Models.zip` onto the Release assets box.

---

## Step 4 — Make the Word Add-in Natively Available in Word

You now have **two ways** other people get **IterLit Cite** natively in Word:

### A. Instant — Already Works Today (Zero Microsoft Review!)
Anyone who downloads IterLit simply opens **Settings (`Ctrl+,`) → Microsoft Word Add-in → Click "Set Up Word Add-in (One-Click)"** (with Word closed).
- IterLit automatically generates & trusts a local HTTPS certificate (pure Rust — no Python, no OpenSSL, no Admin rights), registers the add-in with Word, and embeds it into `Normal.dotm` so **IterLit Cite** natively appears on Word's **References** and **Home** tabs in every new document!

### B. Official Microsoft Word Store (AppSource — Free, Best for University M365 Users)
If colleagues use university/corporate Microsoft 365 accounts that block local Developer Add-ins, publishing to **Microsoft AppSource** (free for Office Add-ins!) lets anyone click **Word → Add-ins → Get Add-ins** and search **"IterLit Cite"**:

1. Download `manifest.production.xml` from your GitHub Release (or `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/manifest.production.xml`).
2. Enroll for free at [partner.microsoft.com](https://partner.microsoft.com/) under **Microsoft 365 and Copilot (Office Store)**.
3. Create a new **Office Add-in** offer named **IterLit Cite** and upload:
   - **Manifest:** `manifest.production.xml`
   - **Store Logo (300×300):** `word_addin/assets/icon-300.png`
   - **Privacy Policy URL:** `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/privacy.html`
   - **Support URL:** `https://<YOUR_GITHUB_USERNAME>.github.io/IterLit/support.html`
   - **Screenshots:** Take 2–3 screenshots (1366×768) of IterLit Cite inside Word (you can even capture them in browser preview at `http://127.0.0.1:8000/word-addin/taskpane.html?demo=1`).
   - **Notes for Certification:** Copy-paste the ready-made reviewer instructions from `word_addin/APPSOURCE_CHECKLIST.md` (Microsoft reviewers can test everything immediately using the built-in Demo Library without installing the desktop app!).

---

## Step 5 — Make the Web Extension 1-Click Downloadable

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
