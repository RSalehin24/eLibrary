//! Loads a ruleset directory (rulesets README, "Layout"): every `lexicons/<name>.txt` becomes a
//! checked lexicon, `ruleset.json`, `labels_bn.json`, `labels_en.json` and `templates/*.json`
//! (D-133) are read strictly by `ruleset_files`, and the directory gets one hash over all of
//! them that a curated document records.
//!
//! The lexicon names the code asks for are listed in `front`, `back` and `entity_rules`; a
//! missing one is an error, never an empty list.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use domain_classify::{BackLexicons, Lexicons};
use domain_compose::EntityRules;
use domain_entities::{Field, Labels, Months, NameLexicons, Ordinals, OrgLexicons, Role, Template};
use domain_ruleset::{Lexicon, LexiconIssue};
use sha2::{Digest, Sha256};

use crate::ruleset_files::{
    FileError, PageLabels, Settings, parse_labels, parse_settings, parse_templates,
};

/// Most lexicon files and largest file read (my limits).
pub const MAX_FILES: usize = 200;
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RulesetError {
    #[error("cannot read `{0}`")]
    Io(String),
    #[error("more than {MAX_FILES} lexicon files")]
    TooMany,
    #[error("lexicon `{0}` is larger than {MAX_FILE_BYTES} bytes")]
    TooLarge(String),
    #[error("lexicon `{0}` is not UTF-8")]
    NotUtf8(String),
    #[error("lexicon `{name}` has bad lines")]
    Lexicon {
        name: String,
        issues: Vec<LexiconIssue>,
    },
    #[error("lexicon `{0}` is missing")]
    Missing(String),
    #[error("file `{name}`: {error}")]
    File { name: String, error: FileError },
    #[error("template id `{0}` is used in two files")]
    DuplicateTemplate(String),
}

/// The lexicons of one ruleset and the hash of the directory they came from.
#[derive(Debug, Clone)]
pub struct Ruleset {
    pub hash: String,
    pub settings: Settings,
    /// The page headings by language (`bn`, `en`).
    pub labels: BTreeMap<String, PageLabels>,
    /// The positional templates of every `templates/*.json`, in file order.
    pub templates: Vec<Template>,
    lexicons: BTreeMap<String, Lexicon>,
}

fn io(path: &Path) -> RulesetError {
    RulesetError::Io(path.display().to_string())
}

fn files_in(dir: &Path) -> Result<Vec<(String, std::path::PathBuf)>, RulesetError> {
    let read = fs::read_dir(dir).map_err(|_| io(dir))?;
    let mut files = Vec::new();
    for entry in read {
        let path = entry.map_err(|_| io(dir))?.path();
        let named = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned);
        let is_txt = path.extension().is_some_and(|e| e == "txt");
        files.extend(named.filter(|_| is_txt).map(|name| (name, path)));
    }
    if files.len() > MAX_FILES {
        return Err(RulesetError::TooMany);
    }
    files.sort();
    Ok(files)
}

fn read_one(name: &str, path: &Path) -> Result<(Vec<u8>, Lexicon), RulesetError> {
    let size = fs::metadata(path).map_err(|_| io(path))?.len();
    if size > MAX_FILE_BYTES {
        return Err(RulesetError::TooLarge(name.to_owned()));
    }
    let bytes = fs::read(path).map_err(|_| io(path))?;
    let text = std::str::from_utf8(&bytes).map_err(|_| RulesetError::NotUtf8(name.to_owned()))?;
    let lexicon = Lexicon::parse(name, text).map_err(|issues| RulesetError::Lexicon {
        name: name.to_owned(),
        issues,
    })?;
    Ok((bytes, lexicon))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A file read for the hash: its path under the ruleset and its bytes.
struct Source {
    name: String,
    bytes: Vec<u8>,
}

fn read_text(dir: &Path, name: &str) -> Result<Source, RulesetError> {
    let path = dir.join(name);
    let size = fs::metadata(&path)
        .map_err(|_| RulesetError::Missing(name.to_owned()))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(RulesetError::TooLarge(name.to_owned()));
    }
    let bytes = fs::read(&path).map_err(|_| io(&path))?;
    Ok(Source {
        name: name.to_owned(),
        bytes,
    })
}

fn text_of(source: &Source) -> Result<&str, RulesetError> {
    std::str::from_utf8(&source.bytes).map_err(|_| RulesetError::NotUtf8(source.name.clone()))
}

fn in_file<T>(source: &Source, read: Result<T, FileError>) -> Result<T, RulesetError> {
    read.map_err(|error| RulesetError::File {
        name: source.name.clone(),
        error,
    })
}

fn json_files(dir: &Path) -> Result<Vec<String>, RulesetError> {
    let Ok(read) = fs::read_dir(dir) else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry in read {
        let path = entry.map_err(|_| io(dir))?.path();
        let file = path.file_name().and_then(|s| s.to_str()).map(str::to_owned);
        let is_json = path.extension().is_some_and(|e| e == "json");
        names.extend(file.filter(|_| is_json));
    }
    if names.len() > MAX_FILES {
        return Err(RulesetError::TooMany);
    }
    names.sort();
    Ok(names)
}

fn feed(hasher: &mut Sha256, name: &str, bytes: &[u8]) {
    hasher.update(name.as_bytes());
    hasher.update([0]);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// Reads `ruleset.json`, `labels_bn.json`, `labels_en.json`, `templates/*.json` and
/// `lexicons/*.txt` of `dir`. The hash covers every file's path and content in path order.
///
/// # Errors
/// [`RulesetError`] for a missing, unreadable, oversized, non-UTF-8 or malformed file.
pub fn load(dir: &Path) -> Result<Ruleset, RulesetError> {
    let mut hasher = Sha256::new();
    let settings_source = read_text(dir, "ruleset.json")?;
    let settings = in_file(&settings_source, parse_settings(text_of(&settings_source)?))?;
    feed(&mut hasher, &settings_source.name, &settings_source.bytes);
    let mut labels = BTreeMap::new();
    for language in ["bn", "en"] {
        let source = read_text(dir, &format!("labels_{language}.json"))?;
        labels.insert(
            language.to_owned(),
            in_file(&source, parse_labels(text_of(&source)?))?,
        );
        feed(&mut hasher, &source.name, &source.bytes);
    }
    let templates = load_templates(dir, &mut hasher)?;
    let mut lexicons = BTreeMap::new();
    for (name, path) in files_in(&dir.join("lexicons"))? {
        let (bytes, lexicon) = read_one(&name, &path)?;
        feed(&mut hasher, &format!("lexicons/{name}"), &bytes);
        lexicons.insert(name, lexicon);
    }
    Ok(Ruleset {
        hash: hex(&hasher.finalize()),
        settings,
        labels,
        templates,
        lexicons,
    })
}

fn load_templates(dir: &Path, hasher: &mut Sha256) -> Result<Vec<Template>, RulesetError> {
    let mut templates: Vec<Template> = Vec::new();
    for name in json_files(&dir.join("templates"))? {
        let source = read_text(dir, &format!("templates/{name}"))?;
        let read = in_file(&source, parse_templates(text_of(&source)?))?;
        feed(hasher, &source.name, &source.bytes);
        add_templates(&mut templates, read)?;
    }
    Ok(templates)
}

/// Appends `read`; an id already held by an earlier file is an error.
fn add_templates(held: &mut Vec<Template>, read: Vec<Template>) -> Result<(), RulesetError> {
    let twice = read.iter().find(|t| held.iter().any(|h| h.id == t.id));
    if let Some(twice) = twice {
        return Err(RulesetError::DuplicateTemplate(twice.id.clone()));
    }
    held.extend(read);
    Ok(())
}

fn numbered_entry<T: std::str::FromStr>(
    prefix: &str,
    (name, lexicon): (&str, &Lexicon),
) -> Option<(T, Lexicon)> {
    let number = name.strip_prefix(prefix)?.parse().ok()?;
    Some((number, lexicon.clone()))
}

impl Ruleset {
    /// The lexicon file `name.txt`.
    ///
    /// # Errors
    /// [`RulesetError::Missing`] when there is no such file.
    pub fn lexicon(&self, name: &str) -> Result<Lexicon, RulesetError> {
        let missing = || RulesetError::Missing(name.to_owned());
        self.lexicons.get(name).cloned().ok_or_else(missing)
    }

    /// The lexicons named `<prefix><number>`, with their numbers, in number order.
    fn numbered<T: std::str::FromStr + Ord>(&self, prefix: &str) -> Vec<(T, Lexicon)> {
        let named = self.lexicons.iter();
        let mut found: Vec<(T, Lexicon)> = named
            .filter_map(|(name, lexicon)| numbered_entry(prefix, (name, lexicon)))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        found
    }

    /// Front-matter lexicons: `dedication_markers`, `info_keys`, `front_headings`,
    /// `chrome_phrases`.
    ///
    /// # Errors
    /// A missing file.
    pub fn front(&self) -> Result<Lexicons, RulesetError> {
        Ok(Lexicons {
            dedication_markers: self.lexicon("dedication_markers")?,
            info_keys: self.lexicon("info_keys")?,
            front_headings: self.lexicon("front_headings")?,
            chrome_phrases: self.lexicon("chrome_phrases")?,
        })
    }

    /// Back-matter lexicons: `back_headings` and `chrome_phrases`.
    ///
    /// # Errors
    /// A missing file.
    pub fn back(&self) -> Result<BackLexicons, RulesetError> {
        Ok(BackLexicons {
            back_headings: self.lexicon("back_headings")?,
            chrome_phrases: self.lexicon("chrome_phrases")?,
        })
    }

    /// Entity lexicons: `label_writer`, `label_translator`, `label_editor`, `label_compiler`,
    /// `label_adaptation`, `label_publisher`, `label_edition`, `label_first_published`,
    /// `label_original`, `honorifics`, `non_person`, `publisher_words`, `address_words`, and
    /// the numbered `month_<1..12>` and `ordinal_<n>` (a book with none reads no dates or
    /// edition numbers).
    ///
    /// # Errors
    /// A missing file.
    pub fn entity_rules(&self) -> Result<EntityRules, RulesetError> {
        let labelled = [
            (Field::Role(Role::Writer), "label_writer"),
            (Field::Role(Role::Translator), "label_translator"),
            (Field::Role(Role::Editor), "label_editor"),
            (Field::Role(Role::Compiler), "label_compiler"),
            (Field::Role(Role::Adaptation), "label_adaptation"),
            (Field::Publisher, "label_publisher"),
            (Field::Edition, "label_edition"),
            (Field::FirstPublished, "label_first_published"),
            (Field::Original, "label_original"),
        ];
        let entries: Result<Vec<(Field, Lexicon)>, RulesetError> = labelled
            .into_iter()
            .map(|(field, name)| Ok((field, self.lexicon(name)?)))
            .collect();
        Ok(EntityRules {
            labels: Labels::new(entries?),
            names: NameLexicons {
                honorifics: self.lexicon("honorifics")?,
                non_person: self.lexicon("non_person")?,
            },
            orgs: OrgLexicons {
                publisher_words: self.lexicon("publisher_words")?,
                address_words: self.lexicon("address_words")?,
            },
            months: Months::new(self.numbered::<u8>("month_")),
            ordinals: Ordinals::new(self.numbered::<u32>("ordinal_")),
        })
    }
}
