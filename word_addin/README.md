# IterLit Cite — Microsoft Word Add-in

Insert single or multi-paper citations, switch between **11 journal citation styles** (Nature, Cell/Cell Reports/Dev. Cell, Science, PNAS, Development, eLife, PLOS, APA 7, Vancouver, Harvard, IEEE) in one click, auto-update numbered & alphabetical bibliographies, and scan/import legacy **Mendeley** or **Zotero** Word citations directly from your local IterLit library.

---

## Recommended: One-Click Setup Inside IterLit (No Python Required)

1. Open the **IterLit** desktop app.
2. Go to **Settings → Microsoft Word Add-in** and click **Install / Set Up Word Add-in**.
   - Generates and trusts the local `localhost` HTTPS certificate (required by Microsoft Word).
   - Registers `manifest.xml` with Microsoft Word automatically (Windows and macOS, no admin rights required).
   - Starts the local HTTPS bridge on `https://localhost:8443`.
3. Restart **Microsoft Word**, then go to **Home → Add-ins → More Add-ins → Developer Add-ins** (macOS: **Insert → Add-ins → My Add-ins**) and click **IterLit Cite**.
4. The **IterLit Cite** button appears right on Word's **References** tab and **Home** tab.

---

## Alternative: Command-Line / Batch Setup

### Windows (No Admin Rights Required)

1. Double-click **`Setup Word Add-in.bat`** inside this folder (`word_addin/`).
   - Click **Yes** if Windows asks to trust the `localhost` certificate for your user account.
   - Registers `manifest.xml` under `HKCU\Software\Microsoft\Office\16.0\Wef\Developer`.
2. Make sure **IterLit** is running, then restart **Microsoft Word** and open **IterLit Cite** from **Developer Add-ins**.

### macOS

```bash
python3 word_addin/setup_word_addin.py
```

This creates and trusts the local certificate in your Login Keychain and copies `manifest.xml` into `~/Library/Containers/com.microsoft.Word/Data/Documents/wef/iterlit-manifest.xml`. Then restart Word for Mac and open **Insert → Add-ins → My Add-ins → IterLit Cite**.

---

## Word Online, GitHub Pages & Microsoft AppSource

- **Local Word Online upload**: Run setup (inside **IterLit Settings** or via `setup_word_addin.py`), open a document in Word Online, and upload `word_addin/manifest.xml` under **Home → Add-ins → More Add-ins → My Add-ins → Upload My Add-in**.
- **Hosted via GitHub Pages or Microsoft AppSource**: Build a self-contained static HTTPS bundle (including a direct `manifest.production.xml` download link) with:
  ```bash
  python word_addin/build_appsource_bundle.py --base-url https://<username>.github.io/IterLit
  ```
  See [APPSOURCE_CHECKLIST.md](APPSOURCE_CHECKLIST.md) for the complete GitHub Pages and Microsoft AppSource deployment guide.

---

## Browser Preview Mode

You can test the exact add-in interface and live citation/bibliography formatting in your regular browser at any time while IterLit is running:

- `http://127.0.0.1:8000/word-addin/taskpane.html`

---

## Uninstall

Unregister directly inside **IterLit → Settings → Microsoft Word Add-in**, double-click **`Uninstall Word Add-in.bat`** on Windows, or run `python word_addin/setup_word_addin.py --uninstall` on any OS.
