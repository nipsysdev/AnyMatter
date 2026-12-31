use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::client::{CliSession, IngestDoc, LabelsDoc, SharedTail, StderrTail};
use crate::expected;

const SEARCH_LIMIT: u32 = 10;
const HANDSHAKE: Duration = Duration::from_secs(30);
const INGEST: Duration = Duration::from_secs(300);
const LABELS: Duration = Duration::from_secs(120);
const SEARCH: Duration = Duration::from_secs(60);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetrievalQuestion {
    id: String,
    query: String,
    gold_email_ids: Vec<String>,
    targets: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RetrievalSet {
    scenario: String,
    questions: Vec<RetrievalQuestion>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchHitRow {
    message_id: String,
}

#[derive(Debug, Deserialize)]
struct SearchMailDoc {
    hits: Vec<SearchHitRow>,
}

#[derive(Debug, Default, Serialize)]
pub struct BucketScore {
    pub hits: usize,
    pub total: usize,
}

#[derive(Debug, Serialize)]
pub struct RetrievalSummary {
    pub scenario_id: String,
    pub questions: usize,
    pub overall_hits: usize,
    pub overall_hit10: f64,
    pub per_class: BTreeMap<String, BucketScore>,
    pub per_mailbox: BTreeMap<String, BucketScore>,
    pub already_hitting_failure_questions: Vec<String>,
}

pub async fn run_lane(
    scenario_dir: &Path,
    cli_path: &Path,
) -> Result<(RetrievalSummary, PathBuf), String> {
    let set_path = scenario_dir.join("retrieval_fr.yaml");
    let set: RetrievalSet = serde_yaml_ng::from_str(
        &std::fs::read_to_string(&set_path)
            .map_err(|err| format!("cannot read {}: {err}", set_path.display()))?,
    )
    .map_err(|err| format!("cannot parse retrieval_fr.yaml: {err}"))?;
    if set.questions.is_empty() {
        return Err("retrieval set holds 0 questions".to_string());
    }
    let manifest = expected::read(&scenario_dir.join("manifest_eval.db"))
        .map_err(|err| format!("cannot read manifest_eval.db: {err}"))?;
    if set.scenario != manifest.scenario_id {
        return Err(format!(
            "retrieval set is for scenario {} but the manifest is {}",
            set.scenario, manifest.scenario_id
        ));
    }
    let corpus_path = std::fs::canonicalize(scenario_dir.join("corpus.mbox"))
        .map_err(|err| format!("cannot resolve corpus.mbox: {err}"))?;
    let sent_path = scenario_dir.join("sent.mbox");
    let sent_present = sent_path.is_file()
        && std::fs::metadata(&sent_path)
            .map(|meta| meta.len() > 0)
            .unwrap_or(false);
    let scratch = std::env::temp_dir().join(format!(
        "anymatter-eval-retrieval-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&scratch)
        .map_err(|err| format!("cannot create {}: {err}", scratch.display()))?;
    let tail: SharedTail = Arc::new(Mutex::new(StderrTail::default()));
    let session = CliSession::spawn(
        cli_path,
        &scratch.join("store.db"),
        None,
        None,
        tail,
        HANDSHAKE,
    )
    .await
    .map_err(|err| {
        let _ = std::fs::remove_dir_all(&scratch);
        err.to_string()
    })?;
    let outcome = lane_against_session(
        &session,
        &set,
        &manifest,
        &corpus_path,
        &sent_path,
        sent_present,
    )
    .await;
    session.shutdown().await;
    let _ = std::fs::remove_dir_all(&scratch);
    let summary = outcome?;
    let record_path = write_run_record(scenario_dir, cli_path, &manifest, &summary)?;
    Ok((summary, record_path))
}

async fn call<T: DeserializeOwned + Send>(
    session: &CliSession,
    tool: &'static str,
    arguments: Option<Map<String, Value>>,
    timeout: Duration,
) -> Result<T, String> {
    session
        .call_doc(tool, tool, arguments, timeout)
        .await
        .map_err(|err| err.to_string())
}

async fn lane_against_session(
    session: &CliSession,
    set: &RetrievalSet,
    manifest: &expected::ExpectedManifest,
    corpus_path: &Path,
    sent_path: &Path,
    sent_present: bool,
) -> Result<RetrievalSummary, String> {
    let ingest: IngestDoc = call(
        session,
        "ingest_corpus",
        path_args(corpus_path, "archive"),
        INGEST,
    )
    .await?;
    let mut imported = ingest.messages;
    if sent_present {
        imported += call::<IngestDoc>(
            session,
            "ingest_corpus",
            path_args(sent_path, "sent"),
            INGEST,
        )
        .await?
        .messages;
    }
    let labels: LabelsDoc = call(session, "eval_labels", None, LABELS).await?;
    let rfc_by_numeric: HashMap<String, String> = labels
        .messages
        .iter()
        .filter_map(|message| {
            message
                .rfc_message_id
                .clone()
                .map(|rfc| (message.message_id.to_string(), rfc))
        })
        .collect();
    if rfc_by_numeric.len() != imported as usize {
        return Err(format!(
            "eval_labels returned {} bare Message-IDs for {imported} imported messages",
            rfc_by_numeric.len()
        ));
    }
    let mut gold: HashMap<String, (String, String)> = HashMap::new();
    for email in &manifest.emails {
        let bare = expected::expected_rfc_message_id_bare(
            &email.id,
            &manifest.scenario_id,
            &email.from_addr,
            email.sender_is_person,
            email.is_mailing_list,
            &email.date_utc,
        )
        .map_err(|err| format!("cannot mint the Message-ID of {}: {err}", email.id))?;
        let mailbox = if email.mailbox == "sent" {
            "sent"
        } else {
            "inbox"
        };
        gold.insert(email.id.clone(), (bare, mailbox.to_string()));
    }
    for question in &set.questions {
        for gold_id in &question.gold_email_ids {
            if let Some((bare, _)) = gold.get(gold_id) {
                if !rfc_by_numeric.values().any(|rfc| rfc == bare) {
                    return Err(format!(
                        "eval_labels returned no Message-ID {bare} for gold {gold_id} named by question {}",
                        question.id
                    ));
                }
            }
        }
    }
    let mut overall_hits = 0usize;
    let mut per_class: BTreeMap<String, BucketScore> = BTreeMap::new();
    let mut per_mailbox: BTreeMap<String, BucketScore> = BTreeMap::new();
    let mut failure_hitting: Vec<String> = Vec::new();
    for question in &set.questions {
        let doc: SearchMailDoc = call(
            session,
            "search_mail_eval",
            search_args(&question.query),
            SEARCH,
        )
        .await?;
        let returned: BTreeSet<String> = doc
            .hits
            .iter()
            .filter_map(|hit| rfc_by_numeric.get(&hit.message_id).cloned())
            .collect();
        let mut gold_mailboxes: BTreeSet<String> = BTreeSet::new();
        let mut hit = false;
        for gold_id in &question.gold_email_ids {
            let (bare, mailbox) = gold
                .get(gold_id)
                .ok_or_else(|| format!("{} names unknown gold email {gold_id}", question.id))?;
            gold_mailboxes.insert(mailbox.clone());
            hit |= returned.contains(bare);
        }
        count(&mut per_class, &question.targets, hit);
        for mailbox in &gold_mailboxes {
            count(&mut per_mailbox, mailbox, hit);
        }
        if hit {
            overall_hits += 1;
            if question.targets != "exact" {
                failure_hitting.push(question.id.clone());
            }
        }
    }
    let questions = set.questions.len();
    Ok(RetrievalSummary {
        scenario_id: manifest.scenario_id.clone(),
        questions,
        overall_hit10: overall_hits as f64 / questions as f64,
        overall_hits,
        per_class,
        per_mailbox,
        already_hitting_failure_questions: failure_hitting,
    })
}

fn count(buckets: &mut BTreeMap<String, BucketScore>, key: &str, hit: bool) {
    let bucket = buckets.entry(key.to_string()).or_default();
    bucket.total += 1;
    if hit {
        bucket.hits += 1;
    }
}

fn path_args(path: &Path, kind: &str) -> Option<Map<String, Value>> {
    let mut map = Map::new();
    map.insert(
        "mbox_path".to_string(),
        Value::String(path.display().to_string()),
    );
    map.insert("mailbox_kind".to_string(), Value::String(kind.to_string()));
    Some(map)
}

fn search_args(terms: &str) -> Option<Map<String, Value>> {
    let mut map = Map::new();
    map.insert("terms".to_string(), Value::String(terms.to_string()));
    map.insert("limit".to_string(), Value::from(SEARCH_LIMIT));
    Some(map)
}

fn write_run_record(
    scenario_dir: &Path,
    cli_path: &Path,
    manifest: &expected::ExpectedManifest,
    summary: &RetrievalSummary,
) -> Result<PathBuf, String> {
    let git = crate::record::GitInfo::discover(Some(scenario_dir));
    let runs_dir = crate::record::runs_dir(git.repo_root.as_deref());
    let doc = serde_json::json!({
        "schema_version": crate::record::RUN_RECORD_SCHEMA_VERSION,
        "scenario_id": summary.scenario_id,
        "world_hash": manifest.world_hash,
        "manifest_sha256": manifest.manifest_sha256,
        "created_utc": chrono::Utc::now().to_rfc3339(),
        "config": { "cli_path": cli_path.display().to_string(), "search_limit": SEARCH_LIMIT, "dirty": git.dirty },
        "overall_hit10": summary.overall_hit10,
        "per_class": summary.per_class,
        "per_mailbox": summary.per_mailbox,
        "already_hitting_failure_questions": summary.already_hitting_failure_questions,
    });
    let stamp = crate::record::utc_stamp(chrono::Utc::now());
    let path = crate::record::mint_record_path(
        &runs_dir,
        &format!("{}-retrieval", summary.scenario_id),
        &stamp,
        &git.short_hash,
        git.dirty,
    )?;
    let json = serde_json::to_string_pretty(&doc)
        .map_err(|err| format!("cannot serialize the retrieval record: {err}"))?;
    std::fs::write(&path, json).map_err(|err| format!("cannot write {}: {err}", path.display()))?;
    Ok(path)
}

pub fn print_summary(summary: &RetrievalSummary) {
    println!(
        "hit@10 overall: {}/{} = {:.3}",
        summary.overall_hits, summary.questions, summary.overall_hit10
    );
    for (class, score) in &summary.per_class {
        println!("class {class}: {} of {}", score.hits, score.total);
    }
    for (mailbox, score) in &summary.per_mailbox {
        println!("mailbox {mailbox}: {} of {}", score.hits, score.total);
    }
    println!(
        "already hitting failure-class questions: {}",
        summary.already_hitting_failure_questions.join(", ")
    );
}
