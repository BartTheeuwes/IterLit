# IterLit Cite — Safe Testing, GitHub Pages & Microsoft AppSource Publishing Playbook

This guide keeps your **local development Word Add-in (`manifest.xml` → `localhost:8443`) completely untouched** (including the One-Click Setup inside **IterLit → Settings → Microsoft Word Add-in**), while preparing everything needed for **GitHub Pages hosting** and **official Microsoft AppSource publication**.

---

## Part 1: Safe Ways to Test Right Now (Zero Risk to Local Setup)

### Option 1 — One-Click Local Setup Inside IterLit Desktop
Open **IterLit → Settings → Microsoft Word Add-in** and click **Install / Set Up Word Add-in** to configure your local HTTPS certificate and Word Desktop sideloading automatically with no Python required.

### Option 2 — Test the Hosted / AppSource Flow in Your Browser Immediately (No Hosting Needed)
While IterLit is running:
- **Live local library mode:** open `http://127.0.0.1:8000/word-addin/taskpane.html`
- **AppSource First-Run / Demo Mode (what Microsoft reviewers see without desktop IterLit):** open `http://127.0.0.1:8000/word-addin/taskpane.html?demo=1`
- **Support & Privacy pages:** open `http://127.0.0.1:8000/word-addin/support.html` and `http://127.0.0.1:8000/word-addin/privacy.html`

In Browser Preview Mode, switch to the **Document** tab to see the interactive **Simulated Word Manuscript** where you can insert citations, click pills to edit at cursor, switch all 11 styles, and generate bibliographies.

### Option 3 — Host on GitHub Pages / Cloudflare Pages & Test in Word Online
If your university Microsoft 365 account blocks Developer Add-ins on Word Desktop, you can test the **real Office.js Word Add-in inside Word on the Web** using a free personal Microsoft account (`outlook.com` / `hotmail.com`):

1. Build and deploy the static HTTPS site (takes ~2 minutes):
   - **GitHub Pages** (free, with direct manifest download link at `<base-url>/manifest.production.xml`):
     ```bash
     python word_addin/build_appsource_bundle.py --base-url https://<username>.github.io/IterLit
     ```
     Deploy `word_addin/dist/site/` to GitHub Pages (e.g., via `gh-pages` branch or GitHub Actions). The build copies `manifest.production.xml` into both `word_addin/dist/` and `word_addin/dist/site/` so users can download it directly from your GitHub Pages site.
   - **Cloudflare Pages** (also free, instant HTTPS):
     ```bash
     python word_addin/build_appsource_bundle.py --base-url https://iterlit-cite.pages.dev
     ```
     Then drag-and-drop `word_addin/dist/site/` into Cloudflare Pages (Direct Upload).
2. Open a blank document in [Word for the Web](https://word.cloud.microsoft/) signed in with a **personal** Microsoft account.
3. Go to **Home → Add-ins → More Add-ins → My Add-ins → Upload My Add-in** and upload `word_addin/dist/manifest.production.xml`.
4. Test **both modes**:
   - **With IterLit Desktop closed:** verifies the AppSource **First-Run Experience** + **Built-in Demo Library** (inserting real Word Content Controls, switching styles, updating bibliography).
   - **With IterLit Desktop running on the same laptop:** click **Connect Desktop** (or `↻`) — the hosted taskpane automatically bridges to your local IterLit (`https://localhost:8443` / `http://127.0.0.1:8000` via Private Network Access CORS headers) and loads your real library!

### Option 4 — Run Microsoft's Official Store Validator Anytime
Before publishing (or whenever you edit the manifest), verify your production manifest passes Microsoft's exact store schema & rules:

```bash
python word_addin/build_appsource_bundle.py --base-url https://cite.yourdomain.com
npx --yes office-addin-manifest validate -p word_addin/dist/manifest.production.xml
```

---

## Part 2: When You Are Ready to Publish on Microsoft AppSource

Everything is already wired up so publishing later is just a checklist:

### 1. Pick a Permanent Public HTTPS URL
Host `word_addin/dist/site/` on a stable HTTPS URL you control (e.g., `https://<username>.github.io/IterLit` or `https://cite.iterlit.app` on GitHub Pages / Cloudflare Pages / Vercel).
*(You can update `taskpane.js` / `taskpane.css` / `taskpane.html` on that static host anytime in the future **without** re-submitting to AppSource—only manifest changes require re-certification!)*

### 2. Build & Validate the Final Bundle
```bash
python word_addin/build_appsource_bundle.py --base-url https://cite.yourdomain.com --version 1.0.0.0
npx --yes office-addin-manifest validate -p word_addin/dist/manifest.production.xml
```
Confirm all checks pass (0 errors, 0 `localhost` URLs).

### 3. Enroll in Microsoft Partner Center (Free for Office Add-ins)
1. Go to [Microsoft Partner Center](https://partner.microsoft.com/) and enroll in the **Microsoft 365 and Copilot (Office Store)** program.
2. Complete publisher identity verification (individual or organization).
3. Create a new **Office Add-in** offer for **IterLit Cite**.

### 4. Ready-to-Use Partner Center Submission Assets
- **Manifest file:** `word_addin/dist/manifest.production.xml`
- **Store Logo (300×300 PNG):** `word_addin/assets/icon-300.png`
- **Privacy Policy URL:** `https://cite.yourdomain.com/privacy.html`
- **Support URL:** `https://cite.yourdomain.com/support.html`
- **Screenshots to capture before submitting (1366×768 PNG):**
  1. IterLit Cite taskpane open in Word inserting a multi-paper citation.
  2. Style & Bib tab switching between Nature / Science / Cell / APA 7 with live bibliography.
  3. Editing an existing citation at cursor with prefix/locator options.

### 5. Ready-to-Paste "Notes for Certification" (for Microsoft Reviewers)
Copy and adapt this into Partner Center's **Notes for Certification** box so Microsoft reviewers can test cleanly on Windows, macOS, and Word on the Web:

> **Testing Instructions for Certification Reviewers**
>
> IterLit Cite is a companion Microsoft Word Add-in for the local IterLit reference manager desktop application, and also includes a **Built-in Demo Library** so all Word citation functionality can be tested immediately across Word for Windows, Word for macOS, and Word on the Web with no login or local installation required.
>
> **Steps to test:**
> 1. Open a blank Word document and click **IterLit Cite** on the **References** (or **Home**) tab.
> 2. Because the optional IterLit desktop companion app is not running on the test machine, the First-Run welcome card appears. Click **Try Built-in Demo Library**.
> 3. In the **References** tab, check 1–2 sample papers and click **Insert Citation** (try adding a prefix/locator via **Options** as well).
> 4. Click inside the inserted citation in Word to verify the **Editing Citation at Cursor** bar opens and allows adding/removing papers or updating options.
> 5. Open the **Style & Bib** tab, click **Insert / Update Bibliography at Cursor**, and switch between numbered styles (e.g. *Nature*, *Science*) and author–year styles (e.g. *Cell*, *APA 7*) to confirm both in-text citations and the bibliography reformat automatically.
> 6. Open the **Document** tab to inspect cited works and click **Locate** to jump to a citation in the manuscript.
>
> **Companion App Disclosure:** Connecting to a user's personal reference library requires the free IterLit desktop application running locally on the user's computer (`localhost`). All citation metadata is stored directly inside the `.docx` file via Word Custom XML Parts. No account, subscription, or external cloud storage is required.
