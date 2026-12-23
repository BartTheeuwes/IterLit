//! Full Citation Style Language (CSL 1.0.2) bibliography & citation engine powered by
//! `hayagriva` + `citationberg`.
//!
//! Capabilities:
//! - **86+ official CSL styles built in offline** (IterLit's 11 featured scientific presets
//!   plus the complete `hayagriva::archive` collection of 82 styles & 63 CSL locales).
//! - **10,800+ official journal styles searchable & installable on demand** from the
//!   Zotero / Citation Style Language repository (`styles.json` + independent & dependent `.csl`
//!   resolution), cached locally under `data/styles/`.
//! - **Custom `.csl` import** from local disk (independent or dependent).
//! - **MEDLINE / ISO-4 journal title abbreviator** so CSL styles requesting
//!   `container-title` (`form="short"`) produce publication-accurate abbreviations.
//! - **Lossless rich output** (`<b>`, `<i>`, `<sup>`, `<sub>`, HTML-escaped) compatible with
//!   Microsoft Word (`IterLit.dotm` VBA runs + Office.js HTML), the docked IterLit Cite sidebar,
//!   and in-app Quick Copy.

use crate::db::Database;
use crate::metadata::{clean_doi, http_client};
use crate::models::{
    CslCatalogEntry, MetadataUpdate, PaperSummary, WordBibliographyBlock, WordBibliographyEntry,
    WordCitationCluster, WordCitationItem, WordFormatResponse, WordFormattedCluster, WordStyleInfo,
};
use anyhow::{Context, Result, bail};
use hayagriva::archive::{ArchivedStyle, locales as archived_locales};
use hayagriva::citationberg::{
    self, CitationFormat, FontStyle, FontVariant, FontWeight, IndependentStyle, Locale, LocaleCode,
    Style, StyleCategory, TextDecoration, VerticalAlign, taxonomy::Locator,
};
use hayagriva::types::{
    Date, EntryType, FormatString, MaybeTyped, Numeric, PageRanges, Person, Publisher, QualifiedUrl,
};
use hayagriva::{
    BibliographyDriver, BibliographyRequest, CitationItem, CitationRequest, CitePurpose, Elem,
    ElemChild, ElemChildren, ElemMeta, Entry, Formatted, Formatting, LocatorPayload,
    SpecificLocator,
};
use once_cell::sync::Lazy;
use parking_lot::RwLock;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/* ==================== Constants & Static Caches ==================== */

const ZOTERO_STYLES_JSON_URL: &str = "https://www.zotero.org/styles-files/styles.json";
const ZOTERO_STYLE_BASE_URL: &str = "https://www.zotero.org/styles/";
const CSL_GITHUB_RAW_BASE: &str =
    "https://raw.githubusercontent.com/citation-style-language/styles/master/";
const CATALOG_CACHE_FILENAME: &str = "csl_catalog_cache.json";
const CATALOG_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

const PARTICLES: &[&str] = &[
    "de", "del", "della", "der", "den", "van", "von", "la", "le", "da", "di", "du", "ten", "ter",
    "al", "el", "st", "st.",
];

/// Featured scientific & general styles shown first in IterLit's UI (preserves exact legacy IDs).
const FEATURED_STYLE_IDS: &[(&str, &str)] = &[
    ("nature", "Nature"),
    ("cell", "Cell / Cell Reports / Dev. Cell"),
    ("science", "Science"),
    ("pnas", "PNAS"),
    ("development", "Development"),
    ("elife", "eLife"),
    ("plos", "PLOS Biology / PLOS ONE"),
    ("apa", "APA 7th Edition"),
    ("vancouver", "Vancouver (ICMJE / NLM)"),
    ("harvard", "Harvard (Cite Them Right)"),
    ("ieee", "IEEE"),
    ("chicago-author-date", "Chicago 18th (Author-Date)"),
    ("american-chemical-society", "ACS (American Chemical Society)"),
    ("american-medical-association", "AMA 11th Edition"),
    ("the-lancet", "The Lancet"),
    ("frontiers", "Frontiers Journals"),
];

static MULTI_WS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static MULTI_SPACE_2_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s{2,}").unwrap());
static TRAILING_INITIALS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[A-Z]{1,3}\.?$").unwrap());
static AND_AMP_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?i)\s+and\s+|\s*&\s*").unwrap());
static ELLIPSIS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"…|\.\.\.").unwrap());
static NON_ALNUM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"[^a-z0-9]+").unwrap());

/// All 63 official CSL locales decoded once from `hayagriva::archive`.
static CSL_LOCALES: Lazy<Vec<Locale>> = Lazy::new(archived_locales);

/// Global default `data/styles` directory registered at startup by `lit-app` and `lit-bridge`.
static GLOBAL_STYLES_DIR: Lazy<RwLock<Option<PathBuf>>> = Lazy::new(|| RwLock::new(None));

/// Parsed CSL style cache keyed by `(styles_dir_key, canonical_style_id)`.
static RESOLVED_STYLE_CACHE: Lazy<RwLock<HashMap<(String, String), Arc<ResolvedStyle>>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

/// Rendered `WordStyleInfo` preview cache keyed by `(styles_dir_key, style_id)`.
static STYLE_INFO_CACHE: Lazy<RwLock<HashMap<(String, String), WordStyleInfo>>> =
    Lazy::new(|| RwLock::new(HashMap::new()));

/// Sample papers used to render live in-text & bibliography previews for every CSL style.
static PREVIEW_PAPERS: Lazy<(HashMap<String, PaperSummary>, Vec<WordCitationCluster>)> =
    Lazy::new(|| {
        let p1 = PaperSummary {
            paper_id: "sample_1".into(),
            title: "Lineage tracing reveals early organogenesis".into(),
            authors: "Marie Minoux, Filippo M. Rijli".into(),
            authors_list: vec!["Marie Minoux".into(), "Filippo M. Rijli".into()],
            journal: "Developmental Cell".into(),
            year: Some(2009),
            volume: "136".into(),
            issue: "4".into(),
            pages: "637-651".into(),
            doi: Some("10.1016/j.devcel.2009.01.001".into()),
            ..Default::default()
        };
        let p2 = PaperSummary {
            paper_id: "sample_2".into(),
            title: "Single-cell molecular map of gastrulation".into(),
            authors: "Tim Lohoff, Alice Smith, Bob Jones".into(),
            authors_list: vec![
                "Tim Lohoff".into(),
                "Alice Smith".into(),
                "Bob Jones".into(),
            ],
            journal: "Nature".into(),
            year: Some(2025),
            volume: "626".into(),
            pages: "123-130".into(),
            doi: Some("10.1038/s41586-025-00001-x".into()),
            ..Default::default()
        };
        let mut map = HashMap::new();
        map.insert(p1.paper_id.clone(), p1);
        map.insert(p2.paper_id.clone(), p2);
        let clusters = vec![WordCitationCluster {
            cluster_id: "sample_c1".into(),
            items: vec![
                WordCitationItem {
                    paper_id: "sample_1".into(),
                    ..Default::default()
                },
                WordCitationItem {
                    paper_id: "sample_2".into(),
                    ..Default::default()
                },
            ],
        }];
        (map, clusters)
    });

/* ==================== Embedded CSL 1.0.2 XML for Featured Styles Not in Archive ==================== */

const SCIENCE_CSL_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Science</title>
    <id>http://www.zotero.org/styles/science</id>
    <category citation-format="numeric"/>
    <category field="science"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name initialize-with=". " delimiter=", " delimiter-precedes-last="always"/>
      <et-al font-style="italic"/>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort><key variable="citation-number"/></sort>
    <layout prefix="(" suffix=")" delimiter=", ">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography et-al-min="6" et-al-use-first="1" second-field-align="flush" entry-spacing="0">
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <group delimiter=", ">
        <text macro="author"/>
        <group delimiter=". ">
          <text variable="title"/>
          <group delimiter=" ">
            <text variable="container-title" form="short" font-style="italic"/>
            <group delimiter=", ">
              <text variable="volume" font-weight="bold"/>
              <text variable="page"/>
            </group>
            <date variable="issued" prefix="(" suffix=")">
              <date-part name="year"/>
            </date>
          </group>
        </group>
      </group>
    </layout>
  </bibliography>
</style>"#;

const PNAS_CSL_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>PNAS</title>
    <id>http://www.zotero.org/styles/pnas</id>
    <category citation-format="numeric"/>
    <category field="science"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name initialize-with=". " delimiter=", " delimiter-precedes-last="always"/>
      <et-al font-style="italic"/>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort><key variable="citation-number"/></sort>
    <layout prefix="(" suffix=")" delimiter=", ">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography et-al-min="6" et-al-use-first="5" second-field-align="flush" entry-spacing="0">
    <layout suffix=".">
      <text variable="citation-number" suffix=". "/>
      <group delimiter=", ">
        <text macro="author"/>
        <group delimiter=". ">
          <text variable="title"/>
          <group delimiter=" ">
            <text variable="container-title" form="short" font-style="italic"/>
            <group delimiter=", ">
              <text variable="volume" font-weight="bold"/>
              <text variable="page"/>
            </group>
            <date variable="issued" prefix="(" suffix=")">
              <date-part name="year"/>
            </date>
          </group>
        </group>
      </group>
    </layout>
  </bibliography>
</style>"#;

const DEVELOPMENT_CSL_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Development</title>
    <id>http://www.zotero.org/styles/development</id>
    <category citation-format="author-date"/>
    <category field="biology"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=", " initialize-with=". " delimiter=", " and="text" delimiter-precedes-last="never"/>
      <et-al font-style="italic"/>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <et-al font-style="italic"/>
      <substitute><text variable="title" form="short"/></substitute>
    </names>
  </macro>
  <macro name="year-date">
    <choose>
      <if variable="issued">
        <date variable="issued"><date-part name="year"/></date>
      </if>
      <else><text term="no date" form="short"/></else>
    </choose>
  </macro>
  <citation et-al-min="3" et-al-use-first="1" disambiguate-add-year-suffix="true" collapse="year">
    <sort>
      <key macro="year-date"/>
      <key macro="author-short"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <group>
          <text macro="year-date"/>
          <text variable="year-suffix"/>
        </group>
        <group delimiter=" ">
          <label variable="locator" form="short"/>
          <text variable="locator"/>
        </group>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true" et-al-min="11" et-al-use-first="10" entry-spacing="0">
    <sort>
      <key macro="author"/>
      <key macro="year-date"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <group delimiter=" ">
        <text macro="author"/>
        <group prefix="(" suffix=").">
          <text macro="year-date"/>
          <text variable="year-suffix"/>
        </group>
        <text variable="title" suffix="."/>
        <text variable="container-title" form="short" font-style="italic"/>
        <group delimiter=", ">
          <text variable="volume" font-weight="bold"/>
          <text variable="page"/>
        </group>
      </group>
    </layout>
  </bibliography>
</style>"#;

const ELIFE_CSL_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>eLife</title>
    <id>http://www.zotero.org/styles/elife</id>
    <category citation-format="author-date"/>
    <category field="biology"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=" " initialize-with="" delimiter=", " delimiter-precedes-last="always"/>
    </names>
  </macro>
  <macro name="author-short">
    <names variable="author">
      <name form="short" and="text" delimiter=", "/>
      <substitute><text variable="title" form="short"/></substitute>
    </names>
  </macro>
  <macro name="year-date">
    <choose>
      <if variable="issued">
        <date variable="issued"><date-part name="year"/></date>
      </if>
      <else><text term="no date" form="short"/></else>
    </choose>
  </macro>
  <citation et-al-min="3" et-al-use-first="1" disambiguate-add-year-suffix="true" collapse="year">
    <sort>
      <key macro="author-short"/>
      <key macro="year-date"/>
    </sort>
    <layout prefix="(" suffix=")" delimiter="; ">
      <group delimiter=", ">
        <text macro="author-short"/>
        <group>
          <text macro="year-date"/>
          <text variable="year-suffix"/>
        </group>
        <group delimiter=" ">
          <label variable="locator" form="short"/>
          <text variable="locator"/>
        </group>
      </group>
    </layout>
  </citation>
  <bibliography hanging-indent="true" et-al-min="11" et-al-use-first="10" entry-spacing="0">
    <sort>
      <key macro="author"/>
      <key macro="year-date"/>
      <key variable="title"/>
    </sort>
    <layout suffix=".">
      <group delimiter=". ">
        <text macro="author"/>
        <group>
          <text macro="year-date"/>
          <text variable="year-suffix"/>
        </group>
        <text variable="title"/>
        <group delimiter=" ">
          <text variable="container-title" form="short" font-style="italic"/>
          <group delimiter=":">
            <text variable="volume" font-weight="bold"/>
            <text variable="page"/>
          </group>
        </group>
      </group>
      <text variable="DOI" prefix=" https://doi.org/"/>
    </layout>
  </bibliography>
</style>"#;

/* ==================== Author Parsing & CSL-JSON Helpers ==================== */

#[derive(Debug, Clone)]
pub struct ParsedAuthor {
    pub family: String,
    pub given: String,
    pub initials_dot: String,
    pub initials_tight: String,
    pub initials_bare: String,
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Parse an author name into family, given, and dotted/tight/bare initials.
pub fn parse_author_name(raw: &str) -> ParsedAuthor {
    let collapsed = MULTI_WS_RE.replace_all(raw.trim(), " ");
    let s = collapsed.trim().trim_matches([',', ';']);
    if s.is_empty() {
        return ParsedAuthor {
            family: "Unknown".into(),
            given: String::new(),
            initials_dot: String::new(),
            initials_tight: String::new(),
            initials_bare: String::new(),
        };
    }

    let (family, given) = if let Some((f, g)) = s.split_once(',') {
        (f.trim().to_string(), g.trim().to_string())
    } else {
        let toks: Vec<&str> = s.split_whitespace().collect();
        if toks.len() == 1 {
            (toks[0].to_string(), String::new())
        } else if TRAILING_INITIALS_RE.is_match(toks[toks.len() - 1]) && toks[0].chars().count() > 2
        {
            (toks[0].to_string(), toks[1..].join(" "))
        } else {
            let mut idx = toks.len() - 1;
            while idx > 1 && PARTICLES.contains(&toks[idx - 1].to_ascii_lowercase().as_str()) {
                idx -= 1;
            }
            (toks[idx..].join(" "), toks[..idx].join(" "))
        }
    };

    let mut init_letters: Vec<char> = Vec::new();
    let given_clean = given.replace('.', " ");
    for tok in given_clean.split(|c: char| c.is_whitespace() || c == '-') {
        let tok = tok.trim();
        if tok.is_empty() {
            continue;
        }
        let char_cnt = tok.chars().count();
        if char_cnt <= 3 && tok.chars().all(|c| c.is_uppercase()) {
            init_letters.extend(tok.chars());
        } else if let Some(first) = tok.chars().next()
            && first.is_alphabetic()
        {
            for up in first.to_uppercase() {
                init_letters.push(up);
            }
        }
    }

    let initials_dot = init_letters
        .iter()
        .map(|ch| format!("{ch}."))
        .collect::<Vec<_>>()
        .join(" ");
    let initials_tight = init_letters
        .iter()
        .map(|ch| format!("{ch}."))
        .collect::<Vec<_>>()
        .join("");
    let initials_bare: String = init_letters.into_iter().collect();

    ParsedAuthor {
        family: if family.is_empty() {
            "Unknown".into()
        } else {
            family
        },
        given,
        initials_dot,
        initials_tight,
        initials_bare,
    }
}

pub fn get_paper_authors(paper: &PaperSummary) -> Vec<ParsedAuthor> {
    let raw_list: Vec<String> = if !paper.authors_list.is_empty() {
        paper
            .authors_list
            .iter()
            .map(|a| a.trim())
            .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("et al."))
            .map(String::from)
            .collect()
    } else if !paper.authors.is_empty() {
        if paper.authors.contains(';') {
            paper
                .authors
                .split(';')
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(String::from)
                .collect()
        } else {
            let cleaned = AND_AMP_RE.replace_all(&paper.authors, ", ");
            let cleaned = ELLIPSIS_RE.replace_all(&cleaned, ",");
            cleaned
                .split(',')
                .map(str::trim)
                .filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("et al."))
                .map(String::from)
                .collect()
        }
    } else {
        Vec::new()
    };

    raw_list.iter().map(|a| parse_author_name(a)).collect()
}

/// Compact author display for Word Add-in & library cards (`"Minoux"`, `"Minoux & Rijli"`, `"Minoux et al."`).
pub fn short_authors_display(paper: &PaperSummary) -> String {
    let auths = get_paper_authors(paper);
    match auths.len() {
        0 => "Unknown".to_string(),
        1 => auths[0].family.clone(),
        2 => format!("{} & {}", auths[0].family, auths[1].family),
        _ => format!("{} et al.", auths[0].family),
    }
}

/// Convert a `PaperSummary` to standard CSL-JSON interoperable with Zotero/Mendeley/Pandoc.
pub fn paper_to_csl_json(paper: &PaperSummary) -> Value {
    let authors = get_paper_authors(paper);
    let mut obj = serde_json::Map::new();
    obj.insert("id".into(), json!(paper.paper_id));
    obj.insert("type".into(), json!("article-journal"));
    obj.insert("title".into(), json!(paper.title));
    obj.insert(
        "author".into(),
        Value::Array(
            authors
                .into_iter()
                .map(|a| json!({ "family": a.family, "given": a.given }))
                .collect(),
        ),
    );
    if !paper.journal.is_empty() {
        obj.insert("container-title".into(), json!(paper.journal));
        let abbr = abbreviate_journal_title(&paper.journal);
        if !abbr.is_empty() {
            obj.insert("container-title-short".into(), json!(abbr));
        }
    }
    if let Some(y) = paper.year {
        obj.insert("issued".into(), json!({ "date-parts": [[y]] }));
    }
    if !paper.volume.is_empty() {
        obj.insert("volume".into(), json!(paper.volume));
    }
    if !paper.issue.is_empty() {
        obj.insert("issue".into(), json!(paper.issue));
    }
    if !paper.pages.is_empty() {
        obj.insert("page".into(), json!(paper.pages));
    }
    if let Some(ref d) = paper.doi
        && !d.is_empty()
    {
        obj.insert("DOI".into(), json!(d));
    }
    if let Some(ref pmid) = paper.pmid
        && !pmid.is_empty()
    {
        obj.insert("PMID".into(), json!(pmid));
    }
    if let Some(ref pmcid) = paper.pmcid
        && !pmcid.is_empty()
    {
        obj.insert("PMCID".into(), json!(pmcid));
    }
    if !paper.url.is_empty() {
        obj.insert("URL".into(), json!(paper.url));
    }
    if !paper.publisher.is_empty() {
        obj.insert("publisher".into(), json!(paper.publisher));
    }
    Value::Object(obj)
}

/* ==================== MEDLINE / ISO-4 Journal Title Abbreviator ==================== */

static KNOWN_JOURNAL_ABBRS: Lazy<HashMap<&'static str, &'static str>> = Lazy::new(|| {
    HashMap::from([
        ("proceedings of the national academy of sciences", "Proc. Natl. Acad. Sci. U.S.A."),
        ("proceedings of the national academy of sciences of the united states of america", "Proc. Natl. Acad. Sci. U.S.A."),
        ("pnas", "Proc. Natl. Acad. Sci. U.S.A."),
        ("nature biotechnology", "Nat. Biotechnol."),
        ("nature cell biology", "Nat. Cell Biol."),
        ("nature chemical biology", "Nat. Chem. Biol."),
        ("nature chemistry", "Nat. Chem."),
        ("nature communications", "Nat. Commun."),
        ("nature ecology & evolution", "Nat. Ecol. Evol."),
        ("nature genetics", "Nat. Genet."),
        ("nature immunology", "Nat. Immunol."),
        ("nature materials", "Nat. Mater."),
        ("nature medicine", "Nat. Med."),
        ("nature metabolism", "Nat. Metab."),
        ("nature methods", "Nat. Methods"),
        ("nature microbiology", "Nat. Microbiol."),
        ("nature neuroscience", "Nat. Neurosci."),
        ("nature physics", "Nat. Phys."),
        ("nature protocols", "Nat. Protoc."),
        ("nature reviews cancer", "Nat. Rev. Cancer"),
        ("nature reviews genetics", "Nat. Rev. Genet."),
        ("nature reviews immunology", "Nat. Rev. Immunol."),
        ("nature reviews molecular cell biology", "Nat. Rev. Mol. Cell Biol."),
        ("nature reviews neuroscience", "Nat. Rev. Neurosci."),
        ("nature structural & molecular biology", "Nat. Struct. Mol. Biol."),
        ("developmental cell", "Dev. Cell"),
        ("molecular cell", "Mol. Cell"),
        ("cell stem cell", "Cell Stem Cell"),
        ("cell reports", "Cell Rep."),
        ("cell metabolism", "Cell Metab."),
        ("cell systems", "Cell Syst."),
        ("cell host & microbe", "Cell Host Microbe"),
        ("current biology", "Curr. Biol."),
        ("cancer cell", "Cancer Cell"),
        ("science advances", "Sci. Adv."),
        ("science translational medicine", "Sci. Transl. Med."),
        ("science signaling", "Sci. Signal."),
        ("science immunology", "Sci. Immunol."),
        ("plos biology", "PLOS Biol."),
        ("plos one", "PLOS ONE"),
        ("plos genetics", "PLOS Genet."),
        ("plos computational biology", "PLOS Comput. Biol."),
        ("plos pathogens", "PLOS Pathog."),
        ("plos medicine", "PLOS Med."),
        ("journal of cell biology", "J. Cell Biol."),
        ("the journal of cell biology", "J. Cell Biol."),
        ("journal of biological chemistry", "J. Biol. Chem."),
        ("the journal of biological chemistry", "J. Biol. Chem."),
        ("journal of neuroscience", "J. Neurosci."),
        ("the journal of neuroscience", "J. Neurosci."),
        ("journal of experimental medicine", "J. Exp. Med."),
        ("the journal of experimental medicine", "J. Exp. Med."),
        ("journal of clinical investigation", "J. Clin. Invest."),
        ("journal of molecular biology", "J. Mol. Biol."),
        ("journal of the american chemical society", "J. Am. Chem. Soc."),
        ("new england journal of medicine", "N. Engl. J. Med."),
        ("the new england journal of medicine", "N. Engl. J. Med."),
        ("the lancet", "Lancet"),
        ("british medical journal", "BMJ"),
        ("journal of the american medical association", "JAMA"),
        ("nucleic acids research", "Nucleic Acids Res."),
        ("genome research", "Genome Res."),
        ("genome biology", "Genome Biol."),
        ("genes & development", "Genes Dev."),
        ("genes and development", "Genes Dev."),
        ("developmental biology", "Dev. Biol."),
        ("molecular biology of the cell", "Mol. Biol. Cell"),
        ("molecular biology and evolution", "Mol. Biol. Evol."),
        ("the embo journal", "EMBO J."),
        ("embo journal", "EMBO J."),
        ("embo reports", "EMBO Rep."),
        ("embo molecular medicine", "EMBO Mol. Med."),
        ("cold spring harbor perspectives in biology", "Cold Spring Harb. Perspect. Biol."),
        ("annual review of cell and developmental biology", "Annu. Rev. Cell Dev. Biol."),
        ("annual review of genetics", "Annu. Rev. Genet."),
        ("annual review of biochemistry", "Annu. Rev. Biochem."),
        ("annual review of neuroscience", "Annu. Rev. Neurosci."),
        ("annual review of immunology", "Annu. Rev. Immunol."),
        ("trends in cell biology", "Trends Cell Biol."),
        ("trends in genetics", "Trends Genet."),
        ("trends in neurosciences", "Trends Neurosci."),
        ("trends in biochemical sciences", "Trends Biochem. Sci."),
        ("trends in immunology", "Trends Immunol."),
        ("current opinion in cell biology", "Curr. Opin. Cell Biol."),
        ("current opinion in genetics & development", "Curr. Opin. Genet. Dev."),
        ("current opinion in neurobiology", "Curr. Opin. Neurobiol."),
        ("biophysical journal", "Biophys. J."),
        ("physical review letters", "Phys. Rev. Lett."),
        ("physical review x", "Phys. Rev. X"),
        ("angewandte chemie international edition", "Angew. Chem. Int. Ed."),
        ("chemical reviews", "Chem. Rev."),
        ("american journal of human genetics", "Am. J. Hum. Genet."),
        ("human molecular genetics", "Hum. Mol. Genet."),
        ("european heart journal", "Eur. Heart J."),
        ("journal of machine learning research", "J. Mach. Learn. Res."),
        ("ieee transactions on pattern analysis and machine intelligence", "IEEE Trans. Pattern Anal. Mach. Intell."),
        ("communications of the acm", "Commun. ACM"),
        ("scientific reports", "Sci. Rep."),
        ("bmc biology", "BMC Biol."),
        ("bmc genomics", "BMC Genomics"),
        ("bmc bioinformatics", "BMC Bioinformatics"),
        ("frontiers in cell and developmental biology", "Front. Cell Dev. Biol."),
        ("frontiers in neuroscience", "Front. Neurosci."),
        ("frontiers in immunology", "Front. Immunol."),
        ("frontiers in genetics", "Front. Genet."),
    ])
});

static ISO4_WORD_ABBRS: Lazy<HashMap<&'static str, &'static str>> = Lazy::new(|| {
    HashMap::from([
        ("academy", "Acad."),
        ("advances", "Adv."),
        ("american", "Am."),
        ("analytical", "Anal."),
        ("anatomy", "Anat."),
        ("anatomical", "Anat."),
        ("annals", "Ann."),
        ("annual", "Annu."),
        ("applied", "Appl."),
        ("archives", "Arch."),
        ("association", "Assoc."),
        ("biochemical", "Biochem."),
        ("biochemistry", "Biochem."),
        ("biological", "Biol."),
        ("biology", "Biol."),
        ("biomedical", "Biomed."),
        ("biophysical", "Biophys."),
        ("biophysics", "Biophys."),
        ("biotechnology", "Biotechnol."),
        ("british", "Br."),
        ("bulletin", "Bull."),
        ("canadian", "Can."),
        ("cardiovascular", "Cardiovasc."),
        ("cellular", "Cell."),
        ("chemical", "Chem."),
        ("chemistry", "Chem."),
        ("clinical", "Clin."),
        ("communications", "Commun."),
        ("comparative", "Comp."),
        ("computational", "Comput."),
        ("computer", "Comput."),
        ("conference", "Conf."),
        ("current", "Curr."),
        ("developmental", "Dev."),
        ("development", "Dev."),
        ("disease", "Dis."),
        ("diseases", "Dis."),
        ("ecology", "Ecol."),
        ("ecological", "Ecol."),
        ("electronic", "Electron."),
        ("electronics", "Electron."),
        ("endocrinology", "Endocrinol."),
        ("engineering", "Eng."),
        ("environmental", "Environ."),
        ("european", "Eur."),
        ("evolution", "Evol."),
        ("evolutionary", "Evol."),
        ("experimental", "Exp."),
        ("frontiers", "Front."),
        ("general", "Gen."),
        ("genetics", "Genet."),
        ("genetic", "Genet."),
        ("human", "Hum."),
        ("immunology", "Immunol."),
        ("infectious", "Infect."),
        ("information", "Inf."),
        ("institute", "Inst."),
        ("intelligence", "Intell."),
        ("international", "Int."),
        ("investigation", "Invest."),
        ("journal", "J."),
        ("laboratory", "Lab."),
        ("letters", "Lett."),
        ("machine", "Mach."),
        ("materials", "Mater."),
        ("mathematical", "Math."),
        ("mathematics", "Math."),
        ("medical", "Med."),
        ("medicine", "Med."),
        ("metabolism", "Metab."),
        ("methods", "Methods"),
        ("microbiology", "Microbiol."),
        ("molecular", "Mol."),
        ("national", "Natl."),
        ("natural", "Nat."),
        ("nature", "Nat."),
        ("neurobiology", "Neurobiol."),
        ("neurology", "Neurol."),
        ("neuroscience", "Neurosci."),
        ("neurosciences", "Neurosci."),
        ("nucleic", "Nucleic"),
        ("oncology", "Oncol."),
        ("opinion", "Opin."),
        ("pathology", "Pathol."),
        ("pediatrics", "Pediatr."),
        ("perspectives", "Perspect."),
        ("pharmacology", "Pharmacol."),
        ("physical", "Phys."),
        ("physics", "Phys."),
        ("physiology", "Physiol."),
        ("physiological", "Physiol."),
        ("proceedings", "Proc."),
        ("protocols", "Protoc."),
        ("psychology", "Psychol."),
        ("quarterly", "Q."),
        ("reports", "Rep."),
        ("research", "Res."),
        ("review", "Rev."),
        ("reviews", "Rev."),
        ("royal", "R."),
        ("science", "Sci."),
        ("sciences", "Sci."),
        ("scientific", "Sci."),
        ("signaling", "Signal."),
        ("society", "Soc."),
        ("structural", "Struct."),
        ("surgery", "Surg."),
        ("systems", "Syst."),
        ("technology", "Technol."),
        ("theoretical", "Theor."),
        ("therapy", "Ther."),
        ("transactions", "Trans."),
        ("translational", "Transl."),
        ("virology", "Virol."),
    ])
});

/// Abbreviate a journal title following MEDLINE / ISO-4 conventions.
/// Single-word titles (e.g. `Nature`, `Cell`, `Science`, `Development`, `eLife`) are kept as-is.
pub fn abbreviate_journal_title(journal: &str) -> String {
    let trimmed = MULTI_WS_RE.replace_all(journal.trim(), " ");
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(&abbr) = KNOWN_JOURNAL_ABBRS.get(lower.as_str()) {
        return abbr.to_string();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    if words.len() <= 1 {
        return trimmed.to_string();
    }
    // If already looks abbreviated (contains periods), preserve it.
    if words.iter().any(|w| w.ends_with('.')) {
        return trimmed.to_string();
    }

    let mut out = Vec::with_capacity(words.len());
    for (i, &w) in words.iter().enumerate() {
        let clean = w.trim_matches(|c: char| matches!(c, ',' | ':' | ';'));
        let wl = clean.to_ascii_lowercase();
        if matches!(
            wl.as_str(),
            "of" | "the" | "and" | "in" | "for" | "on" | "to" | "a" | "an" | "&" | "de" | "des"
                | "du" | "la" | "le" | "der" | "die" | "das" | "und"
        ) {
            // Keep leading "The" dropped, drop stop-words throughout
            if i == 0 || out.len() > 0 {
                continue;
            }
        }
        if let Some(&abbr) = ISO4_WORD_ABBRS.get(wl.as_str()) {
            out.push(abbr.to_string());
        } else {
            out.push(clean.to_string());
        }
    }
    if out.is_empty() {
        trimmed.to_string()
    } else {
        out.join(" ")
    }
}

/* ==================== Global Styles Dir & Style Resolution ==================== */

/// Register the writable `data/styles` directory once at startup so all formatting and
/// listing calls automatically include user-installed `.csl` files.
pub fn set_styles_dir(dir: PathBuf) {
    let mut guard = GLOBAL_STYLES_DIR.write();
    *guard = Some(dir);
    drop(guard);
    invalidate_style_cache();
}

pub fn get_styles_dir() -> Option<PathBuf> {
    GLOBAL_STYLES_DIR.read().clone()
}

pub fn invalidate_style_cache() {
    RESOLVED_STYLE_CACHE.write().clear();
    STYLE_INFO_CACHE.write().clear();
}

#[derive(Debug, Clone)]
struct ResolvedStyle {
    id: String,
    display_name: String,
    source: String, // "featured" | "builtin" | "installed"
    csl_id: String,
    category: String, // "numeric" | "author-year" | "note" | "label"
    locale_override: Option<LocaleCode>,
    style: IndependentStyle,
}

fn sanitize_style_slug(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("http://www.zotero.org/styles/")
        .or_else(|| trimmed.strip_prefix("https://www.zotero.org/styles/"))
        .or_else(|| trimmed.strip_prefix("http://typst.org/csl/"))
        .unwrap_or(trimmed);
    let stripped = stripped
        .strip_suffix(".csl")
        .or_else(|| stripped.strip_suffix(".CSL"))
        .unwrap_or(stripped);
    stripped
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect::<String>()
        .to_ascii_lowercase()
}

fn style_category_from_independent(style: &IndependentStyle) -> String {
    for cat in &style.info.category {
        if let StyleCategory::CitationFormat { format } = cat {
            return match format {
                CitationFormat::Numeric => "numeric".to_string(),
                CitationFormat::AuthorDate | CitationFormat::Author => "author-year".to_string(),
                CitationFormat::Note => "note".to_string(),
                CitationFormat::Label => "label".to_string(),
            };
        }
    }
    if style.settings.class == citationberg::StyleClass::Note {
        "note".to_string()
    } else {
        "author-year".to_string()
    }
}

fn canonical_archived_slug(a: ArchivedStyle) -> String {
    // Prefer short familiar IDs for IterLit's featured presets
    match a {
        ArchivedStyle::AmericanPsychologicalAssociation => "apa".to_string(),
        ArchivedStyle::NlmCitationSequence => "vancouver".to_string(),
        ArchivedStyle::HarvardCiteThemRight => "harvard".to_string(),
        ArchivedStyle::PublicLibraryOfScience => "plos".to_string(),
        ArchivedStyle::InstituteOfElectricalAndElectronicsEngineers => "ieee".to_string(),
        ArchivedStyle::Nature => "nature".to_string(),
        ArchivedStyle::Cell => "cell".to_string(),
        _ => a
            .names()
            .first()
            .copied()
            .unwrap_or_else(|| {
                a.csl_id()
                    .rsplit('/')
                    .next()
                    .unwrap_or("nature")
            })
            .to_string(),
    }
}

fn lookup_archived_style(slug: &str) -> Option<ArchivedStyle> {
    let low = slug.trim().to_ascii_lowercase();
    match low.as_str() {
        "harvard" => return Some(ArchivedStyle::HarvardCiteThemRight),
        "vancouver" | "nlm-citation-sequence" => return Some(ArchivedStyle::NlmCitationSequence),
        "apa" | "american-psychological-association" => {
            return Some(ArchivedStyle::AmericanPsychologicalAssociation);
        }
        "ieee" | "institute-of-electrical-and-electronics-engineers" => {
            return Some(ArchivedStyle::InstituteOfElectricalAndElectronicsEngineers);
        }
        "plos" | "public-library-of-science" | "plos-biology" | "plos-one" => {
            return Some(ArchivedStyle::PublicLibraryOfScience);
        }
        "nature" => return Some(ArchivedStyle::Nature),
        "cell" => return Some(ArchivedStyle::Cell),
        _ => {}
    }
    ArchivedStyle::by_name(&low)
        .or_else(|| ArchivedStyle::by_id(&format!("http://www.zotero.org/styles/{low}")))
        .or_else(|| ArchivedStyle::by_id(slug))
}

fn lookup_embedded_scientific_xml(slug: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match slug {
        "science" => Some(("science", "Science", SCIENCE_CSL_XML)),
        "pnas" | "proceedings-of-the-national-academy-of-sciences" => {
            Some(("pnas", "PNAS", PNAS_CSL_XML))
        }
        "development" => Some(("development", "Development", DEVELOPMENT_CSL_XML)),
        "elife" => Some(("elife", "eLife", ELIFE_CSL_XML)),
        _ => None,
    }
}

fn parse_csl_file_in_dir(
    slug: &str,
    styles_dir: &Path,
    depth: u8,
) -> Option<ResolvedStyle> {
    if depth > 4 || slug.is_empty() {
        return None;
    }
    let path = styles_dir.join(format!("{slug}.csl"));
    let xml = fs::read_to_string(&path).ok()?;
    let parsed = Style::from_xml(&xml).ok()?;
    match parsed {
        Style::Independent(ind) => {
            let name = ind.info.title.value.trim().to_string();
            let csl_id = ind.info.id.clone();
            let category = style_category_from_independent(&ind);
            Some(ResolvedStyle {
                id: slug.to_string(),
                display_name: if name.is_empty() {
                    slug.to_string()
                } else {
                    name
                },
                source: "installed".to_string(),
                csl_id,
                category,
                locale_override: ind.default_locale.clone(),
                style: ind,
            })
        }
        Style::Dependent(dep) => {
            let parent_slug = sanitize_style_slug(&dep.parent_link.href);
            let parent = resolve_style_uncached(&parent_slug, Some(styles_dir), depth + 1)?;
            let name = dep.info.title.value.trim().to_string();
            let category = dep
                .info
                .category
                .iter()
                .find_map(|c| match c {
                    StyleCategory::CitationFormat { format } => Some(match format {
                        CitationFormat::Numeric => "numeric".to_string(),
                        CitationFormat::AuthorDate | CitationFormat::Author => {
                            "author-year".to_string()
                        }
                        CitationFormat::Note => "note".to_string(),
                        CitationFormat::Label => "label".to_string(),
                    }),
                    _ => None,
                })
                .unwrap_or_else(|| parent.category.clone());
            Some(ResolvedStyle {
                id: slug.to_string(),
                display_name: if name.is_empty() {
                    parent.display_name.clone()
                } else {
                    name
                },
                source: "installed".to_string(),
                csl_id: dep.info.id.clone(),
                category,
                locale_override: dep.default_locale.or(parent.locale_override),
                style: parent.style,
            })
        }
    }
}

fn resolve_style_uncached(
    raw_id: &str,
    styles_dir: Option<&Path>,
    depth: u8,
) -> Option<ResolvedStyle> {
    let slug = sanitize_style_slug(raw_id);
    if slug.is_empty() {
        return None;
    }

    // 1. User-installed `.csl` in `data/styles/` takes priority (allows overriding any style!)
    if let Some(dir) = styles_dir
        && let Some(custom) = parse_csl_file_in_dir(&slug, dir, depth)
    {
        return Some(custom);
    }

    // 2. Embedded featured biomedical styles (`science`, `pnas`, `development`, `elife`)
    if let Some((canon_id, title, xml)) = lookup_embedded_scientific_xml(&slug)
        && let Ok(ind) = IndependentStyle::from_xml(xml)
    {
        let category = style_category_from_independent(&ind);
        let csl_id = ind.info.id.clone();
        return Some(ResolvedStyle {
            id: canon_id.to_string(),
            display_name: title.to_string(),
            source: "featured".to_string(),
            csl_id,
            category,
            locale_override: ind.default_locale.clone(),
            style: ind,
        });
    }

    // 3. Built-in `hayagriva::archive::ArchivedStyle` (82 official CSL styles)
    if let Some(archived) = lookup_archived_style(&slug)
        && let Style::Independent(ind) = archived.get()
    {
        let canon_id = canonical_archived_slug(archived);
        let featured_label = FEATURED_STYLE_IDS
            .iter()
            .find(|(fid, _)| *fid == canon_id)
            .map(|(_, name)| *name);
        let display_name = featured_label
            .map(String::from)
            .unwrap_or_else(|| archived.display_name().to_string());
        let source = if featured_label.is_some() {
            "featured".to_string()
        } else {
            "builtin".to_string()
        };
        let category = style_category_from_independent(&ind);
        return Some(ResolvedStyle {
            id: canon_id,
            display_name,
            source,
            csl_id: archived.csl_id().to_string(),
            category,
            locale_override: ind.default_locale.clone(),
            style: ind,
        });
    }

    None
}

fn resolve_style_or_default(style_id: &str, styles_dir: Option<&Path>) -> Arc<ResolvedStyle> {
    let dir_key = styles_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let slug = sanitize_style_slug(style_id);
    let cache_key = (dir_key.clone(), slug.clone());

    if let Some(hit) = RESOLVED_STYLE_CACHE.read().get(&cache_key) {
        return hit.clone();
    }

    let resolved = resolve_style_uncached(&slug, styles_dir, 0).unwrap_or_else(|| {
        resolve_style_uncached("nature", styles_dir, 0)
            .expect("built-in Nature CSL style must always resolve")
    });
    let arc = Arc::new(resolved);
    RESOLVED_STYLE_CACHE.write().insert(cache_key, arc.clone());
    arc
}

/* ==================== PaperSummary -> hayagriva::Entry Mapping ==================== */

fn parsed_author_to_person(a: &ParsedAuthor) -> Person {
    // Split leading name particles (e.g. "van der Berg" -> prefix: "van der", name: "Berg")
    let fam_tokens: Vec<&str> = a.family.split_whitespace().collect();
    let mut split_at = 0usize;
    while split_at + 1 < fam_tokens.len()
        && PARTICLES.contains(&fam_tokens[split_at].to_ascii_lowercase().as_str())
    {
        split_at += 1;
    }
    let (prefix, name) = if split_at > 0 {
        (
            Some(fam_tokens[..split_at].join(" ")),
            fam_tokens[split_at..].join(" "),
        )
    } else {
        (None, a.family.clone())
    };
    let given_name = (!a.given.trim().is_empty()).then(|| a.given.trim().to_string());
    Person {
        name,
        given_name,
        prefix,
        suffix: None,
        comma_suffix: false,
        alias: None,
    }
}

fn paper_to_hayagriva_entry(paper: &PaperSummary) -> Entry {
    let mut entry = Entry::new(&paper.paper_id, EntryType::Article);

    let title_clean = if paper.title.trim().is_empty() {
        "Untitled"
    } else {
        paper.title.trim().trim_end_matches('.')
    };
    entry.set_title(FormatString::with_value(title_clean));

    let authors = get_paper_authors(paper);
    if !authors.is_empty() {
        entry.set_authors(authors.iter().map(parsed_author_to_person).collect());
    }

    if let Some(y) = paper.year {
        entry.set_date(Date::from_year(y));
    }

    let pages_clean = paper.pages.trim();
    if !pages_clean.is_empty() {
        let normalized_pages = pages_clean.replace(['–', '—'], "-");
        let Ok(pr) = MaybeTyped::<PageRanges>::from_str(&normalized_pages);
        entry.set_page_range(pr);
    }

    if let Some(ref doi) = paper.doi {
        if let Some(cleaned) = clean_doi(doi) {
            entry.set_doi(cleaned);
        } else if !doi.trim().is_empty() {
            entry.set_doi(doi.trim().to_string());
        }
    }
    if let Some(ref pmid) = paper.pmid
        && !pmid.trim().is_empty()
    {
        entry.set_pmid(pmid.trim().to_string());
    }
    if let Some(ref pmcid) = paper.pmcid
        && !pmcid.trim().is_empty()
    {
        entry.set_pmcid(pmcid.trim().to_string());
    }
    if let Some(ref arxiv) = paper.arxiv_id
        && !arxiv.trim().is_empty()
    {
        entry.set_arxiv(arxiv.trim().to_string());
    }
    if !paper.url.trim().is_empty()
        && let Ok(qurl) = QualifiedUrl::from_str(paper.url.trim())
    {
        entry.set_url(qurl);
    }
    if !paper.publisher.trim().is_empty() {
        entry.set_publisher(Publisher::new(
            Some(FormatString::with_value(paper.publisher.trim())),
            None,
        ));
    }

    // Attach Periodical parent carrying journal title (+ MEDLINE/ISO-4 short title), volume, issue
    let journal = paper.journal.trim();
    let vol = paper.volume.trim();
    let iss = paper.issue.trim();
    if !journal.is_empty() || !vol.is_empty() || !iss.is_empty() {
        let mut parent = Entry::new(&format!("{}_periodical", paper.paper_id), EntryType::Periodical);
        if !journal.is_empty() {
            let abbr = abbreviate_journal_title(journal);
            if !abbr.is_empty() && abbr != journal {
                parent.set_title(FormatString::with_short(journal, abbr));
            } else {
                parent.set_title(FormatString::with_value(journal));
            }
        }
        if !vol.is_empty() {
            let Ok(v) = MaybeTyped::<Numeric>::from_str(vol);
            parent.set_volume(v);
        }
        if !iss.is_empty() {
            let Ok(i) = MaybeTyped::<Numeric>::from_str(iss);
            parent.set_issue(i);
        }
        entry.set_parents(vec![parent]);
    }

    entry
}

fn parse_locator(raw: &str) -> Option<(Locator, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    let prefixes: &[(&str, Locator)] = &[
        ("pp.", Locator::Page),
        ("p.", Locator::Page),
        ("pages ", Locator::Page),
        ("page ", Locator::Page),
        ("figs.", Locator::Figure),
        ("fig.", Locator::Figure),
        ("figures ", Locator::Figure),
        ("figure ", Locator::Figure),
        ("ch.", Locator::Chapter),
        ("chap.", Locator::Chapter),
        ("chapter ", Locator::Chapter),
        ("sec.", Locator::Section),
        ("sect.", Locator::Section),
        ("section ", Locator::Section),
        ("§", Locator::Section),
        ("eq.", Locator::Custom),
        ("table ", Locator::Custom),
    ];
    for &(pref, loc) in prefixes {
        if low.starts_with(pref) {
            let rest = trimmed[pref.len()..].trim();
            if !rest.is_empty() {
                if loc == Locator::Custom {
                    return Some((Locator::Custom, trimmed.to_string()));
                }
                return Some((loc, rest.to_string()));
            }
        }
    }
    // Pure numeric / range (e.g. "42" or "12-15") defaults to Page locator; otherwise Custom
    let looks_numeric = trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '-' | '–' | ',' | ' '));
    if looks_numeric {
        Some((Locator::Page, trimmed.to_string()))
    } else {
        Some((Locator::Custom, trimmed.to_string()))
    }
}

/* ==================== Lossless Hayagriva AST -> (HTML, Plain Text) Renderer ==================== */

fn render_formatted_span(f: &Formatted, html_out: &mut String, plain_out: &mut String) {
    if f.text.is_empty() {
        return;
    }
    plain_out.push_str(&f.text);
    let escaped = html_escape(&f.text);
    let fmt: Formatting = f.formatting;

    let mut open_tags = Vec::new();
    let mut close_tags = Vec::new();

    match fmt.vertical_align {
        VerticalAlign::Sup => {
            open_tags.push("<sup>");
            close_tags.push("</sup>");
        }
        VerticalAlign::Sub => {
            open_tags.push("<sub>");
            close_tags.push("</sub>");
        }
        _ => {}
    }
    if fmt.font_weight == FontWeight::Bold {
        open_tags.push("<b>");
        close_tags.push("</b>");
    }
    if fmt.font_style == FontStyle::Italic {
        open_tags.push("<i>");
        close_tags.push("</i>");
    }
    if fmt.text_decoration == TextDecoration::Underline {
        open_tags.push("<u>");
        close_tags.push("</u>");
    }
    if fmt.font_variant == FontVariant::SmallCaps {
        open_tags.push("<span style=\"font-variant:small-caps\">");
        close_tags.push("</span>");
    }

    for t in &open_tags {
        html_out.push_str(t);
    }
    html_out.push_str(&escaped);
    for t in close_tags.iter().rev() {
        html_out.push_str(t);
    }
}

fn render_elem_child(
    child: &ElemChild,
    item_affixes: Option<&[(String, String)]>,
    html_out: &mut String,
    plain_out: &mut String,
) {
    match child {
        ElemChild::Text(t) => render_formatted_span(t, html_out, plain_out),
        ElemChild::Link { text, .. } => render_formatted_span(text, html_out, plain_out),
        ElemChild::Markup(m) => {
            plain_out.push_str(m);
            html_out.push_str(&html_escape(m));
        }
        ElemChild::Transparent { .. } => {}
        ElemChild::Elem(e) => render_elem(e, item_affixes, html_out, plain_out),
    }
}

fn render_elem(
    elem: &Elem,
    item_affixes: Option<&[(String, String)]>,
    html_out: &mut String,
    plain_out: &mut String,
) {
    if let Some(affixes) = item_affixes
        && let Some(ElemMeta::Entry(idx)) = elem.meta
        && let Some((pref, suff)) = affixes.get(idx)
    {
        if !pref.is_empty() {
            plain_out.push_str(pref);
            plain_out.push(' ');
            html_out.push_str(&html_escape(pref));
            html_out.push(' ');
        }
        render_elem_children(&elem.children, Some(affixes), html_out, plain_out);
        if !suff.is_empty() {
            if !suff.starts_with([',', ';', '.', ':', ')']) {
                plain_out.push(' ');
                html_out.push(' ');
            }
            plain_out.push_str(suff);
            html_out.push_str(&html_escape(suff));
        }
        return;
    }

    render_elem_children(&elem.children, item_affixes, html_out, plain_out);
}

fn render_elem_children(
    children: &ElemChildren,
    item_affixes: Option<&[(String, String)]>,
    html_out: &mut String,
    plain_out: &mut String,
) {
    for child in &children.0 {
        render_elem_child(child, item_affixes, html_out, plain_out);
    }
}

/// Inject cluster-level prefix/suffix when numeric range collapsing drops `ElemMeta::Entry` nodes.
fn apply_fallback_cluster_affixes(
    html: &mut String,
    plain: &mut String,
    first_prefix: &str,
    last_suffix: &str,
) {
    if first_prefix.is_empty() && last_suffix.is_empty() {
        return;
    }
    let pref_txt = if first_prefix.is_empty() {
        String::new()
    } else {
        format!("{first_prefix} ")
    };
    let suff_txt = if last_suffix.is_empty() {
        String::new()
    } else if last_suffix.starts_with([',', ';', '.', ':']) {
        last_suffix.to_string()
    } else {
        format!(" {last_suffix}")
    };

    // Preserve outer `<sup>...</sup>`, `(...)`, or `[...]` wrappers cleanly
    if html.starts_with("<sup>") && html.ends_with("</sup>") {
        let inner = &html[5..html.len() - 6];
        *html = format!(
            "<sup>{}{}{}</sup>",
            html_escape(&pref_txt),
            inner,
            html_escape(&suff_txt)
        );
        *plain = format!("{pref_txt}{plain}{suff_txt}");
    } else if (plain.starts_with('(') && plain.ends_with(')'))
        || (plain.starts_with('[') && plain.ends_with(']'))
    {
        let open_c = plain.chars().next().unwrap();
        let close_c = plain.chars().last().unwrap();
        let inner_p = &plain[open_c.len_utf8()..plain.len() - close_c.len_utf8()];
        *plain = format!("{open_c}{pref_txt}{inner_p}{suff_txt}{close_c}");
        if html.starts_with(open_c) && html.ends_with(close_c) {
            let inner_h = &html[open_c.len_utf8()..html.len() - close_c.len_utf8()];
            *html = format!(
                "{open_c}{}{inner_h}{}{close_c}",
                html_escape(&pref_txt),
                html_escape(&suff_txt)
            );
        } else {
            *html = format!(
                "{}{}{}",
                html_escape(&pref_txt),
                html,
                html_escape(&suff_txt)
            );
        }
    } else {
        *plain = format!("{pref_txt}{plain}{suff_txt}");
        *html = format!(
            "{}{}{}",
            html_escape(&pref_txt),
            html,
            html_escape(&suff_txt)
        );
    }
}

fn has_entry_meta(children: &ElemChildren) -> bool {
    children.0.iter().any(|c| match c {
        ElemChild::Elem(e) => {
            matches!(e.meta, Some(ElemMeta::Entry(_))) || has_entry_meta(&e.children)
        }
        _ => false,
    })
}

fn clean_spaces(s: &str) -> String {
    MULTI_SPACE_2_RE.replace_all(s, " ").trim().to_string()
}

/* ==================== Core Public Formatting APIs ==================== */

fn build_style_info_from_resolved(resolved: &ResolvedStyle) -> WordStyleInfo {
    let (sample_papers, sample_clusters) = &*PREVIEW_PAPERS;
    let formatted = format_document_with_resolved(sample_papers, resolved, sample_clusters);
    let example_intext = formatted
        .clusters
        .first()
        .map(|c| {
            if resolved.style.citation.layout.vertical_align == Some(VerticalAlign::Sup)
                || c.html.starts_with("<sup>")
            {
                let sup = to_unicode_superscript(&c.text);
                format!("…lineage tracing{sup}.")
            } else {
                format!("…lineage tracing {}.", c.text)
            }
        })
        .unwrap_or_default();
    let example_bib = formatted
        .bibliography
        .entries
        .first()
        .map(|e| e.text.clone())
        .unwrap_or_default();

    WordStyleInfo {
        id: resolved.id.clone(),
        name: resolved.display_name.clone(),
        category: resolved.category.clone(),
        example_intext,
        example_bib,
        source: resolved.source.clone(),
        csl_id: resolved.csl_id.clone(),
    }
}

fn to_unicode_superscript(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            '-' | '–' => '⁻',
            ',' => '˒',
            other => other,
        })
        .collect()
}

/// Return full `WordStyleInfo` for a specific style ID (cached).
pub fn get_style_info(style_id: &str) -> WordStyleInfo {
    let dir = get_styles_dir();
    get_style_info_with_dir(style_id, dir.as_deref())
}

pub fn get_style_info_with_dir(style_id: &str, styles_dir: Option<&Path>) -> WordStyleInfo {
    let resolved = resolve_style_or_default(style_id, styles_dir);
    let dir_key = styles_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = (dir_key, resolved.id.clone());
    if let Some(hit) = STYLE_INFO_CACHE.read().get(&key) {
        return hit.clone();
    }
    let info = build_style_info_from_resolved(&resolved);
    STYLE_INFO_CACHE.write().insert(key, info.clone());
    info
}

/// Return all available citation styles:
/// 1. Featured scientific presets (in curated display order),
/// 2. User-installed / downloaded `.csl` styles in `data/styles/`,
/// 3. Remaining built-in `hayagriva::archive` official CSL styles (alphabetical).
pub fn list_styles() -> Vec<WordStyleInfo> {
    let dir = get_styles_dir();
    list_styles_with_dir(dir.as_deref())
}

pub fn list_styles_with_dir(styles_dir: Option<&Path>) -> Vec<WordStyleInfo> {
    let mut out = Vec::with_capacity(96);
    let mut seen = HashSet::new();

    // 1. Featured styles first
    for &(fid, _) in FEATURED_STYLE_IDS {
        let info = get_style_info_with_dir(fid, styles_dir);
        if seen.insert(info.id.clone()) {
            out.push(info);
        }
    }

    // 2. User-installed custom/downloaded `.csl` files in `styles_dir`
    if let Some(dir) = styles_dir {
        for info in list_installed_custom_styles(dir) {
            if seen.insert(info.id.clone()) {
                out.push(info);
            }
        }
    }

    // 3. Remaining built-in `hayagriva::archive` styles
    let mut builtins: Vec<WordStyleInfo> = Vec::new();
    for &archived in ArchivedStyle::all() {
        let slug = canonical_archived_slug(archived);
        if seen.contains(&slug) {
            continue;
        }
        let info = get_style_info_with_dir(&slug, styles_dir);
        if seen.insert(info.id.clone()) {
            builtins.push(info);
        }
    }
    builtins.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out.extend(builtins);
    out
}

/// List only user-installed / downloaded `.csl` styles stored in `styles_dir`.
pub fn list_installed_custom_styles(styles_dir: &Path) -> Vec<WordStyleInfo> {
    let Ok(entries) = fs::read_dir(styles_dir) else {
        return Vec::new();
    };
    let mut slugs: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if p.is_file()
                && p.extension()
                    .and_then(|x| x.to_str())
                    .is_some_and(|x| x.eq_ignore_ascii_case("csl"))
            {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .map(sanitize_style_slug)
                    .filter(|s| !s.is_empty())
            } else {
                None
            }
        })
        .collect();
    slugs.sort();
    slugs.dedup();

    let mut out = Vec::new();
    for slug in slugs {
        if parse_csl_file_in_dir(&slug, styles_dir, 0).is_some() {
            out.push(get_style_info_with_dir(&slug, Some(styles_dir)));
        }
    }
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out
}

/// Format ONE bibliography entry as `(html, plain_text)` using the CSL engine.
pub fn format_bibliography_entry(
    paper: &PaperSummary,
    style_id: &str,
    _number: Option<usize>,
    _disambig_letter: &str,
) -> (String, String) {
    let mut map = HashMap::new();
    map.insert(paper.paper_id.clone(), paper.clone());
    let clusters = vec![WordCitationCluster {
        cluster_id: "single".to_string(),
        items: vec![WordCitationItem {
            paper_id: paper.paper_id.clone(),
            ..Default::default()
        }],
    }];
    let resp = format_document_citations(&map, style_id, &clusters);
    if let Some(entry) = resp.bibliography.entries.into_iter().next() {
        (entry.html, entry.text)
    } else {
        let fallback = format!("{} ({}).", paper.title, paper.year.unwrap_or(0));
        (html_escape(&fallback), fallback)
    }
}

/// Format a list of papers into a complete sorted/numbered bibliography `(html, plain_text)`
/// for Quick Copy or bibliography export inside IterLit.
pub fn format_bibliography_list(papers: &[PaperSummary], style_id: &str) -> (String, String) {
    let dir = get_styles_dir();
    format_bibliography_list_with_dir(papers, style_id, dir.as_deref())
}

pub fn format_bibliography_list_with_dir(
    papers: &[PaperSummary],
    style_id: &str,
    styles_dir: Option<&Path>,
) -> (String, String) {
    let mut map = HashMap::with_capacity(papers.len());
    let mut clusters = Vec::with_capacity(papers.len());
    for (i, p) in papers.iter().filter(|p| !p.is_supplement).enumerate() {
        map.insert(p.paper_id.clone(), p.clone());
        clusters.push(WordCitationCluster {
            cluster_id: format!("bib_{i}"),
            items: vec![WordCitationItem {
                paper_id: p.paper_id.clone(),
                ..Default::default()
            }],
        });
    }
    if clusters.is_empty() {
        return (String::new(), String::new());
    }
    let resp = format_document_citations_with_dir(&map, style_id, &clusters, styles_dir);
    (resp.bibliography.html, resp.bibliography.text)
}

/// Format one or more papers as an in-text citation `(html, plain_text)` for Quick Copy.
pub fn format_intext_citation_list(papers: &[PaperSummary], style_id: &str) -> (String, String) {
    let dir = get_styles_dir();
    let mut map = HashMap::with_capacity(papers.len());
    let mut items = Vec::with_capacity(papers.len());
    for p in papers.iter().filter(|p| !p.is_supplement) {
        map.insert(p.paper_id.clone(), p.clone());
        items.push(WordCitationItem {
            paper_id: p.paper_id.clone(),
            ..Default::default()
        });
    }
    if items.is_empty() {
        return (String::new(), String::new());
    }
    let clusters = vec![WordCitationCluster {
        cluster_id: "quick".to_string(),
        items,
    }];
    let resp = format_document_citations_with_dir(&map, style_id, &clusters, dir.as_deref());
    resp.clusters
        .into_iter()
        .next()
        .map(|c| (c.html, c.text))
        .unwrap_or_default()
}

/// Format every in-text citation cluster in a Word document AND produce the matching
/// sorted/numbered Bibliography using the official CSL 1.0.2 engine.
pub fn format_document_citations(
    papers_by_id: &HashMap<String, PaperSummary>,
    style_id: &str,
    clusters: &[WordCitationCluster],
) -> WordFormatResponse {
    let dir = get_styles_dir();
    format_document_citations_with_dir(papers_by_id, style_id, clusters, dir.as_deref())
}

pub fn format_document_citations_with_dir(
    papers_by_id: &HashMap<String, PaperSummary>,
    style_id: &str,
    clusters: &[WordCitationCluster],
    styles_dir: Option<&Path>,
) -> WordFormatResponse {
    let resolved = resolve_style_or_default(style_id, styles_dir);
    let mut resp = format_document_with_resolved(papers_by_id, &resolved, clusters);
    // Attach full cached style metadata (including preview strings)
    let dir_key = styles_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let key = (dir_key, resolved.id.clone());
    if let Some(hit) = STYLE_INFO_CACHE.read().get(&key) {
        resp.style = hit.clone();
    } else {
        let info = build_style_info_from_resolved(&resolved);
        STYLE_INFO_CACHE.write().insert(key, info.clone());
        resp.style = info;
    }
    resp
}

fn format_document_with_resolved(
    papers_by_id: &HashMap<String, PaperSummary>,
    resolved: &ResolvedStyle,
    clusters: &[WordCitationCluster],
) -> WordFormatResponse {
    let style = &resolved.style;
    let locales = &*CSL_LOCALES;
    let effective_locale = resolved
        .locale_override
        .clone()
        .or_else(|| style.default_locale.clone())
        .or_else(|| Some(LocaleCode::en_us()));

    // Pre-build `hayagriva::Entry` for every referenced paper so all `CitationItem`s share stable borrows
    let mut entries_by_id: HashMap<String, Entry> = HashMap::new();
    for cl in clusters {
        for item in &cl.items {
            if !item.paper_id.is_empty()
                && !entries_by_id.contains_key(&item.paper_id)
                && let Some(p) = papers_by_id.get(&item.paper_id)
            {
                entries_by_id.insert(item.paper_id.clone(), paper_to_hayagriva_entry(p));
            }
        }
    }

    // Prepare owned locator strings per cluster so references live through `driver.finish()`
    struct PreparedCluster {
        cluster_id: String,
        valid_items: Vec<(String, Option<(Locator, String)>, bool, String, String)>,
    }

    let mut prepared: Vec<PreparedCluster> = Vec::with_capacity(clusters.len());
    for cl in clusters {
        let mut valid_items = Vec::new();
        for it in &cl.items {
            if entries_by_id.contains_key(&it.paper_id) {
                let loc = parse_locator(&it.locator);
                valid_items.push((
                    it.paper_id.clone(),
                    loc,
                    it.suppress_author,
                    it.prefix.trim().to_string(),
                    it.suffix.trim().to_string(),
                ));
            }
        }
        prepared.push(PreparedCluster {
            cluster_id: cl.cluster_id.clone(),
            valid_items,
        });
    }

    let mut driver = BibliographyDriver::new();
    let mut non_empty_cluster_indices: Vec<usize> = Vec::new();
    let is_note_style = style.settings.class == citationberg::StyleClass::Note;

    for (idx, prep) in prepared.iter().enumerate() {
        if prep.valid_items.is_empty() {
            continue;
        }
        let mut citems = Vec::with_capacity(prep.valid_items.len());
        for (pid, loc_opt, suppress_author, _, _) in &prep.valid_items {
            let entry = &entries_by_id[pid];
            let specific_loc = loc_opt
                .as_ref()
                .map(|(loc_kind, loc_str)| SpecificLocator(*loc_kind, LocatorPayload::Str(loc_str.as_str())));
            let purpose = if *suppress_author && resolved.category != "numeric" {
                Some(CitePurpose::Year)
            } else {
                None
            };
            citems.push(CitationItem::new(
                entry,
                specific_loc,
                effective_locale.clone(),
                false,
                purpose,
            ));
        }
        let note_num = if is_note_style {
            Some(non_empty_cluster_indices.len() + 1)
        } else {
            None
        };
        driver.citation(CitationRequest::new(
            citems,
            style,
            effective_locale.clone(),
            locales,
            note_num,
        ));
        non_empty_cluster_indices.push(idx);
    }

    let rendered = driver.finish(BibliographyRequest::new(
        style,
        effective_locale,
        locales,
    ));

    // Map rendered citations back to original cluster slots
    let mut rendered_iter = rendered.citations.into_iter();
    let non_empty_set: HashSet<usize> = non_empty_cluster_indices.into_iter().collect();
    let mut formatted_clusters = Vec::with_capacity(prepared.len());

    for (idx, prep) in prepared.iter().enumerate() {
        if !non_empty_set.contains(&idx) {
            formatted_clusters.push(WordFormattedCluster {
                cluster_id: prep.cluster_id.clone(),
                html: "[Missing reference]".into(),
                text: "[Missing reference]".into(),
            });
            continue;
        }
        let Some(rc) = rendered_iter.next() else {
            formatted_clusters.push(WordFormattedCluster {
                cluster_id: prep.cluster_id.clone(),
                html: "[Missing reference]".into(),
                text: "[Missing reference]".into(),
            });
            continue;
        };

        let affixes: Vec<(String, String)> = prep
            .valid_items
            .iter()
            .map(|(_, _, _, p, s)| (p.clone(), s.clone()))
            .collect();
        let any_affix = affixes.iter().any(|(p, s)| !p.is_empty() || !s.is_empty());
        let entry_nodes_present = has_entry_meta(&rc.citation);

        let mut html = String::new();
        let mut plain = String::new();
        if any_affix && entry_nodes_present {
            render_elem_children(&rc.citation, Some(&affixes), &mut html, &mut plain);
        } else {
            render_elem_children(&rc.citation, None, &mut html, &mut plain);
            if any_affix {
                let first_pref = affixes.first().map(|(p, _)| p.as_str()).unwrap_or("");
                let last_suff = affixes.last().map(|(_, s)| s.as_str()).unwrap_or("");
                apply_fallback_cluster_affixes(&mut html, &mut plain, first_pref, last_suff);
            }
        }

        // Preserve explicit `<sup>` wrapper if the citation layout itself carries superscript vertical_align
        let is_sup_layout = style.citation.layout.vertical_align == Some(VerticalAlign::Sup);
        if is_sup_layout && !html.starts_with("<sup>") && !html.is_empty() {
            html = format!("<sup>{html}</sup>");
        }

        formatted_clusters.push(WordFormattedCluster {
            cluster_id: prep.cluster_id.clone(),
            html: html.trim().to_string(),
            text: plain.trim().to_string(),
        });
    }

    // Render bibliography items
    let mut bib_entries = Vec::new();
    let mut bib_p_tags = Vec::new();
    let hanging = rendered
        .bibliography
        .as_ref()
        .map(|b| b.hanging_indent)
        .unwrap_or(resolved.category != "numeric");
    let indent_style = if hanging {
        "margin:0 0 6pt 24pt;text-indent:-24pt;font-size:10.5pt;line-height:1.35;"
    } else {
        "margin:0 0 5pt 22pt;text-indent:-22pt;font-size:10.5pt;line-height:1.35;"
    };

    if let Some(bib) = rendered.bibliography {
        for (idx0, item) in bib.items.into_iter().enumerate() {
            let mut html = String::new();
            let mut plain = String::new();

            if let Some(first) = &item.first_field {
                let mut f_html = String::new();
                let mut f_plain = String::new();
                render_elem_child(first, None, &mut f_html, &mut f_plain);
                if !f_plain.is_empty() {
                    html.push_str(&f_html);
                    plain.push_str(&f_plain);
                    if !f_plain.ends_with(' ') {
                        html.push(' ');
                        plain.push(' ');
                    }
                }
            }

            render_elem_children(&item.content, None, &mut html, &mut plain);
            let h = clean_spaces(&html);
            let t = clean_spaces(&plain);
            bib_p_tags.push(format!(r#"<p style="{indent_style}">{h}</p>"#));
            bib_entries.push(WordBibliographyEntry {
                paper_id: item.key,
                index: idx0 + 1,
                html: h,
                text: t,
            });
        }
    }

    let bibliography_html = bib_p_tags.join("\n");
    let bibliography_text = bib_entries
        .iter()
        .map(|e| e.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    let basic_style_info = WordStyleInfo {
        id: resolved.id.clone(),
        name: resolved.display_name.clone(),
        category: resolved.category.clone(),
        example_intext: String::new(),
        example_bib: String::new(),
        source: resolved.source.clone(),
        csl_id: resolved.csl_id.clone(),
    };

    WordFormatResponse {
        style: basic_style_info,
        clusters: formatted_clusters,
        bibliography: WordBibliographyBlock {
            count: bib_entries.len(),
            entries: bib_entries,
            html: bibliography_html,
            text: bibliography_text,
        },
    }
}

/* ==================== 10,800+ CSL Style Repository Search & One-Click Install ==================== */

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedCatalogEntry {
    id: String,
    title: String,
    category: String,
    dependent: bool,
    #[serde(default)]
    fields: Vec<String>,
}

fn parse_zotero_styles_json(raw: &str) -> Result<Vec<CachedCatalogEntry>> {
    let val: Value = serde_json::from_str(raw).context("Invalid CSL catalog JSON")?;
    let arr = val
        .as_array()
        .or_else(|| val.get("styles").and_then(Value::as_array))
        .context("CSL catalog JSON missing styles array")?;

    let mut out = Vec::with_capacity(arr.len());
    let mut seen = HashSet::new();

    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let raw_id = obj
            .get("name")
            .or_else(|| obj.get("id"))
            .or_else(|| obj.get("href"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let id = sanitize_style_slug(raw_id);
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&id)
            .to_string();
        let dependent = match obj.get("dependent") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
            _ => false,
        };

        let mut category = String::new();
        if let Some(fmt) = obj.get("format").and_then(Value::as_str) {
            category = normalize_catalog_format(fmt);
        }
        let mut fields = Vec::new();
        if let Some(cats) = obj.get("categories").and_then(Value::as_array) {
            for c in cats.iter().filter_map(Value::as_str) {
                let norm = normalize_catalog_format(c);
                if matches!(norm.as_str(), "numeric" | "author-year" | "note" | "label")
                    && category.is_empty()
                {
                    category = norm;
                } else {
                    fields.push(c.to_string());
                }
            }
        }
        if let Some(farr) = obj.get("fields").and_then(Value::as_array) {
            for f in farr.iter().filter_map(Value::as_str) {
                if !fields.iter().any(|x| x == f) {
                    fields.push(f.to_string());
                }
            }
        }
        if category.is_empty() {
            category = "author-year".to_string();
        }

        out.push(CachedCatalogEntry {
            id,
            title,
            category,
            dependent,
            fields,
        });
    }

    Ok(out)
}

fn normalize_catalog_format(s: &str) -> String {
    match s.trim().to_ascii_lowercase().as_str() {
        "numeric" => "numeric".to_string(),
        "author-date" | "author-year" | "author" => "author-year".to_string(),
        "note" => "note".to_string(),
        "label" => "label".to_string(),
        other => other.to_string(),
    }
}

fn load_or_fetch_csl_catalog(
    styles_dir: &Path,
    force_refresh: bool,
) -> Result<Vec<CachedCatalogEntry>> {
    let _ = fs::create_dir_all(styles_dir);
    let cache_path = styles_dir.join(CATALOG_CACHE_FILENAME);

    if !force_refresh
        && cache_path.is_file()
        && let Ok(meta) = fs::metadata(&cache_path)
        && let Ok(modified) = meta.modified()
        && SystemTime::now()
            .duration_since(modified)
            .is_ok_and(|age| age < CATALOG_CACHE_TTL)
        && let Ok(raw) = fs::read_to_string(&cache_path)
        && let Ok(parsed) = serde_json::from_str::<Vec<CachedCatalogEntry>>(&raw)
        && !parsed.is_empty()
    {
        return Ok(parsed);
    }

    // Fetch fresh 10,800+ catalog from Zotero's official public CSL styles index
    let client = http_client(15)?;
    let resp = client
        .get(ZOTERO_STYLES_JSON_URL)
        .send()
        .context("Could not reach Zotero CSL Styles Repository")?;
    if !resp.status().is_success() {
        bail!(
            "CSL Styles Repository returned HTTP {}",
            resp.status().as_u16()
        );
    }
    let body = resp.text()?;
    let entries = parse_zotero_styles_json(&body)?;
    if entries.is_empty() {
        bail!("CSL Styles Repository catalog was empty");
    }

    if let Ok(serialized) = serde_json::to_string(&entries) {
        let _ = fs::write(&cache_path, serialized);
    }
    Ok(entries)
}

/// Search the official 10,800+ CSL Style Repository (cached locally for 7 days).
/// Falls back cleanly to the offline built-in catalog if the user has no internet access.
pub fn search_csl_catalog(
    styles_dir: &Path,
    query: &str,
    limit: usize,
    force_refresh: bool,
) -> Result<Vec<CslCatalogEntry>> {
    let installed_ids: HashSet<String> = list_styles_with_dir(Some(styles_dir))
        .into_iter()
        .map(|s| s.id)
        .collect();

    let catalog = load_or_fetch_csl_catalog(styles_dir, force_refresh)?;
    let q_clean = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = q_clean.split_whitespace().collect();

    let mut scored: Vec<(i32, CslCatalogEntry)> = Vec::new();
    for item in catalog {
        let title_low = item.title.to_ascii_lowercase();
        let id_low = item.id.to_ascii_lowercase();

        let score = if tokens.is_empty() {
            if !item.dependent { 10 } else { 1 }
        } else {
            let hay = format!("{title_low} {id_low} {}", item.fields.join(" ").to_ascii_lowercase());
            if !tokens.iter().all(|tok| hay.contains(tok)) {
                continue;
            }
            let mut s = 100;
            if id_low == q_clean || title_low == q_clean {
                s += 500;
            } else if title_low.starts_with(&q_clean) || id_low.starts_with(&q_clean) {
                s += 250;
            } else if title_low.contains(&q_clean) {
                s += 120;
            }
            if !item.dependent {
                s += 40;
            }
            // Prefer shorter/closer journal titles when tied
            s -= (item.title.len() as i32).min(80) / 4;
            s
        };

        let is_installed = installed_ids.contains(&item.id)
            || lookup_archived_style(&item.id).is_some()
            || lookup_embedded_scientific_xml(&item.id).is_some();
        scored.push((
            score,
            CslCatalogEntry {
                id: item.id,
                title: item.title,
                category: item.category,
                dependent: item.dependent,
                fields: item.fields,
                installed: is_installed,
            },
        ));
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.title.to_ascii_lowercase().cmp(&b.1.title.to_ascii_lowercase()))
    });

    Ok(scored
        .into_iter()
        .take(limit.clamp(1, 200))
        .map(|(_, e)| e)
        .collect())
}

fn download_csl_xml_by_slug(slug: &str) -> Result<String> {
    let client = http_client(15)?;
    let urls = [
        format!("{ZOTERO_STYLE_BASE_URL}{slug}"),
        format!("{CSL_GITHUB_RAW_BASE}{slug}.csl"),
        format!("{CSL_GITHUB_RAW_BASE}dependent/{slug}.csl"),
    ];
    let mut last_err = String::new();
    for url in &urls {
        match client.get(url).send() {
            Ok(resp) if resp.status().is_success() => {
                let text = resp.text().unwrap_or_default();
                if text.contains("<style") && text.contains("</style>") {
                    return Ok(text);
                }
                last_err = format!("Unexpected response body from {url}");
            }
            Ok(resp) => {
                last_err = format!("HTTP {} from {url}", resp.status().as_u16());
            }
            Err(err) => {
                last_err = format!("{err}");
            }
        }
    }
    bail!("Could not download CSL style '{slug}': {last_err}")
}

/// Download, validate, and cache an official CSL style (automatically resolving & caching
/// its independent parent if it is a dependent journal alias).
pub fn install_csl_style(styles_dir: &Path, style_id: &str) -> Result<WordStyleInfo> {
    let slug = sanitize_style_slug(style_id);
    if slug.is_empty() {
        bail!("Invalid CSL style identifier");
    }
    fs::create_dir_all(styles_dir)?;

    // Already built in? Return immediately without downloading anything.
    if lookup_embedded_scientific_xml(&slug).is_some() || lookup_archived_style(&slug).is_some() {
        return Ok(get_style_info_with_dir(&slug, Some(styles_dir)));
    }

    let xml = download_csl_xml_by_slug(&slug)?;
    install_csl_xml_inner(styles_dir, &slug, &xml, 0)
}

fn install_csl_xml_inner(
    styles_dir: &Path,
    slug: &str,
    xml: &str,
    depth: u8,
) -> Result<WordStyleInfo> {
    if depth > 3 {
        bail!("Dependent CSL style chain exceeded maximum depth");
    }
    let parsed = Style::from_xml(xml)
        .map_err(|e| anyhow::anyhow!("Invalid CSL XML for '{slug}': {e}"))?;

    if let Style::Dependent(dep) = &parsed {
        let parent_slug = sanitize_style_slug(&dep.parent_link.href);
        if parent_slug.is_empty() {
            bail!("Dependent style '{slug}' is missing an independent-parent link");
        }
        let parent_available = lookup_embedded_scientific_xml(&parent_slug).is_some()
            || lookup_archived_style(&parent_slug).is_some()
            || styles_dir.join(format!("{parent_slug}.csl")).is_file();
        if !parent_available {
            let parent_xml = download_csl_xml_by_slug(&parent_slug)?;
            let _ = install_csl_xml_inner(styles_dir, &parent_slug, &parent_xml, depth + 1)?;
        }
    }

    let target_path = styles_dir.join(format!("{slug}.csl"));
    fs::write(&target_path, xml)?;
    invalidate_style_cache();
    Ok(get_style_info_with_dir(slug, Some(styles_dir)))
}

/// Import a user-supplied local `.csl` file into `styles_dir`, validating its CSL XML and
/// automatically downloading its parent style if it is a dependent alias.
pub fn import_local_csl_file(styles_dir: &Path, src_path: &Path) -> Result<WordStyleInfo> {
    let xml = fs::read_to_string(src_path)
        .with_context(|| format!("Could not read CSL file {}", src_path.display()))?;
    let parsed = Style::from_xml(&xml)
        .map_err(|e| anyhow::anyhow!("Not a valid CSL 1.0 style file: {e}"))?;

    let info_id = match &parsed {
        Style::Independent(i) => i.info.id.as_str(),
        Style::Dependent(d) => d.info.id.as_str(),
    };
    let mut slug = sanitize_style_slug(info_id);
    if slug.is_empty() || slug.contains("http") {
        slug = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(sanitize_style_slug)
            .unwrap_or_default();
    }
    if slug.is_empty() {
        slug = "custom-style".to_string();
    }

    fs::create_dir_all(styles_dir)?;
    install_csl_xml_inner(styles_dir, &slug, &xml, 0)
}

/// Remove a user-installed `.csl` file from `styles_dir`.
pub fn remove_installed_csl_style(styles_dir: &Path, style_id: &str) -> Result<bool> {
    let slug = sanitize_style_slug(style_id);
    if slug.is_empty() {
        return Ok(false);
    }
    let path = styles_dir.join(format!("{slug}.csl"));
    if path.is_file() {
        fs::remove_file(&path)?;
        invalidate_style_cache();
        Ok(true)
    } else {
        Ok(false)
    }
}

/* ==================== Legacy Mendeley / Zotero Word Citation Matcher ==================== */

fn norm_match_title(t: &str) -> String {
    let low = t.to_ascii_lowercase();
    NON_ALNUM_RE.replace_all(&low, " ").trim().to_string()
}

/// Match citations extracted from Mendeley Desktop / Mendeley Cite / Zotero Word fields
/// (CSL-JSON objects) against the IterLit library, optionally importing missing papers.
pub fn match_legacy_csl_items(
    db: &Database,
    items: &[Value],
    import_missing: bool,
) -> Result<Vec<Value>> {
    let all_main: Vec<PaperSummary> = db
        .list_papers()?
        .into_iter()
        .filter(|p| !p.is_supplement)
        .collect();
    let mut by_doi: HashMap<String, PaperSummary> = HashMap::new();
    let mut by_title: HashMap<String, PaperSummary> = HashMap::new();
    for p in all_main {
        if let Some(ref d) = p.doi {
            let dl = d.trim().to_ascii_lowercase();
            if !dl.is_empty() {
                by_doi.insert(dl, p.clone());
            }
        }
        if !p.title.is_empty() {
            by_title.insert(norm_match_title(&p.title), p);
        }
    }

    let mut results = Vec::with_capacity(items.len());

    for raw in items {
        let doi_raw = raw
            .get("DOI")
            .or_else(|| raw.get("doi"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let doi = clean_doi(doi_raw).map(|d| d.to_ascii_lowercase());
        let title = raw
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let year: Option<i32> = raw
            .get("issued")
            .and_then(|iss| iss.get("date-parts"))
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
            })
            .map(|y| y as i32)
            .or_else(|| {
                raw.get("year").and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                        .map(|y| y as i32)
                })
            });

        let mut matched: Option<PaperSummary> = None;
        if let Some(ref d) = doi
            && let Some(p) = by_doi.get(d)
        {
            matched = Some(p.clone());
        } else if !title.is_empty() {
            let nt = norm_match_title(&title);
            if let Some(p) = by_title.get(&nt) {
                matched = Some(p.clone());
            } else if nt.len() >= 18 {
                for (k, p) in &by_title {
                    if k.contains(&nt) || nt.contains(k.as_str()) {
                        matched = Some(p.clone());
                        break;
                    }
                }
            }
        }

        let mut imported = false;
        if matched.is_none() && import_missing && (!title.is_empty() || doi.is_some()) {
            let mut auth_list = Vec::new();
            if let Some(arr) = raw.get("author").and_then(Value::as_array) {
                for a in arr {
                    if let Some(obj) = a.as_object() {
                        let given = obj.get("given").and_then(Value::as_str).unwrap_or("").trim();
                        let family = obj.get("family").and_then(Value::as_str).unwrap_or("").trim();
                        let nm = format!("{given} {family}").trim().to_string();
                        if !nm.is_empty() {
                            auth_list.push(nm);
                        }
                    } else if let Some(s) = a.as_str() {
                        let s = s.trim();
                        if !s.is_empty() {
                            auth_list.push(s.to_string());
                        }
                    }
                }
            }
            let authors_short = auth_list.iter().take(4).cloned().collect::<Vec<_>>().join(", ");
            let meta = MetadataUpdate {
                title: Some(if !title.is_empty() {
                    title.clone()
                } else {
                    doi.clone().unwrap_or_default()
                }),
                authors: (!authors_short.is_empty()).then_some(authors_short),
                authors_list: (!auth_list.is_empty()).then_some(auth_list),
                journal: raw
                    .get("container-title")
                    .or_else(|| raw.get("journal"))
                    .and_then(Value::as_str)
                    .map(String::from),
                year,
                volume: raw.get("volume").and_then(Value::as_str).map(String::from),
                issue: raw.get("issue").and_then(Value::as_str).map(String::from),
                pages: raw
                    .get("page")
                    .or_else(|| raw.get("pages"))
                    .and_then(Value::as_str)
                    .map(String::from),
                doi: doi.clone(),
                metadata_status: Some("extracted".to_string()),
                metadata_source: Some("mendeley_word".to_string()),
                ..Default::default()
            };
            let created = db.create_reference_record(&meta)?;
            if let Some(ref d) = created.doi {
                by_doi.insert(d.to_ascii_lowercase(), created.clone());
            }
            if !created.title.is_empty() {
                by_title.insert(norm_match_title(&created.title), created.clone());
            }
            matched = Some(created);
            imported = true;
        }

        results.push(json!({
            "source_id": raw.get("id").cloned().unwrap_or(Value::Null),
            "title": title,
            "doi": doi,
            "year": year,
            "matched_paper_id": matched.as_ref().map(|p| p.paper_id.clone()),
            "matched_title": matched.as_ref().map(|p| p.title.clone()),
            "imported": imported,
        }));
    }

    Ok(results)
}
