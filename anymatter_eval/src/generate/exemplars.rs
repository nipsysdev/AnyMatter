use super::spec::EmailJob;
use super::stable_hash;
use crate::schema::EmailClass;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The eight type directories the pack ships; `dir_for` only ever
/// returns one of these, so a missing or empty directory is a load
/// error rather than a silent skip at pick time.
const TYPE_DIRS: &[&str] = &[
    "calendar",
    "mailing_list",
    "notification",
    "otp",
    "personal",
    "phishing",
    "spam",
    "transactional",
];

const PROVENANCE_PREFIX: &str = "x-anymatter-exemplar-";

/// One reference email with its provenance headers removed; only the
/// stripped text is prompt material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exemplar {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct ExemplarPack {
    dirs: BTreeMap<String, Vec<Exemplar>>,
}

impl ExemplarPack {
    pub fn load() -> Result<Self, String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("exemplars");
        Self::load_from(&root)
    }

    pub fn load_from(root: &Path) -> Result<Self, String> {
        let mut dirs = BTreeMap::new();
        for dir_name in TYPE_DIRS {
            let exemplars = load_dir(&root.join(dir_name), dir_name)
                .map_err(|err| format!("exemplar pack {}: {err}", root.display()))?;
            dirs.insert((*dir_name).to_string(), exemplars);
        }
        Ok(ExemplarPack { dirs })
    }

    pub fn pick(&self, dir: &str, email_id: &str) -> Option<&Exemplar> {
        let exemplars = self.dirs.get(dir)?;
        let index = (stable_hash(&[email_id]) % exemplars.len() as u64) as usize;
        Some(&exemplars[index])
    }

    pub fn dir_names(&self) -> Vec<&str> {
        self.dirs.keys().map(String::as_str).collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Exemplar> {
        self.dirs.values().flatten()
    }
}

fn load_dir(dir: &Path, kind: &str) -> Result<Vec<Exemplar>, String> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|err| format!("cannot read type dir '{}': {err}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "eml"))
        .collect();
    paths.sort();
    if paths.is_empty() {
        return Err(format!("type dir '{}' holds no exemplars", dir.display()));
    }
    paths
        .iter()
        .map(|path| {
            let content = std::fs::read_to_string(path)
                .map_err(|err| format!("cannot read '{}': {err}", path.display()))?;
            let (text, safe_usage) =
                parse_exemplar(&content).map_err(|err| format!("'{}': {err}", path.display()))?;
            if safe_usage == "structure-only" {
                return Err(format!(
                    "'{}' is marked structure-only; its text may never enter a prompt",
                    path.display()
                ));
            }
            Ok(Exemplar {
                kind: kind.to_string(),
                text,
            })
        })
        .collect()
}

/// Split one .eml into its prompt-safe text (real RFC 822 headers plus
/// body, provenance headers and their folded continuations removed)
/// and its safe-usage mode.
fn parse_exemplar(content: &str) -> Result<(String, String), String> {
    let (header_block, body) = match content.find("\n\n") {
        Some(index) => (&content[..index], &content[index + 2..]),
        None => (content, ""),
    };
    let mut provenance_seen = false;
    let mut safe_usage = String::new();
    let mut kept: Vec<&str> = Vec::new();
    let mut dropping = false;
    for line in header_block.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.starts_with(PROVENANCE_PREFIX) {
            provenance_seen = true;
            dropping = true;
            if lower.starts_with("x-anymatter-exemplar-safe-usage:") {
                safe_usage = line
                    .split_once(':')
                    .map(|(_, value)| value.trim().to_string())
                    .unwrap_or_default();
            }
            continue;
        }
        if dropping && (line.starts_with(' ') || line.starts_with('\t')) {
            continue;
        }
        dropping = false;
        kept.push(line);
    }
    if !provenance_seen {
        return Err("no X-AnyMatter-Exemplar provenance headers".to_string());
    }
    Ok((
        format!("{}\n\n{}", kept.join("\n"), body),
        safe_usage.to_string(),
    ))
}

/// The exemplar directory an email grounds in, by precedence: OTP
/// overrides everything, spam-flagged mail splits on the reply-to
/// divergence tell, mailing-list posts ground in list traffic, and the
/// class maps to its closest bulk/personal shape. Newsletter-class
/// mail grounds in `notification` — the weekly-digest specimen is the
/// pack's only sectioned bulk issue with a footer and unsubscribe line
/// (there is no newsletter directory).
pub fn dir_for(job: &EmailJob) -> &'static str {
    let email = &job.email;
    if job.spec.otp.is_some() {
        return "otp";
    }
    if email.flags.spam {
        let diverged = email
            .reply_to
            .as_ref()
            .is_some_and(|reply_to| reply_to.address != email.sender.address);
        return if diverged { "phishing" } else { "spam" };
    }
    if email.flags.is_mailing_list {
        return "mailing_list";
    }
    match email.class {
        EmailClass::Personal => "personal",
        EmailClass::Newsletter | EmailClass::Notification | EmailClass::Automated => "notification",
        EmailClass::Transactional => "transactional",
        EmailClass::Calendar => "calendar",
    }
}
