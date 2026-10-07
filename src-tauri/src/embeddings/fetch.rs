//! App-managed first-run fetch of the e5-small model files. The
//! installer ships no weights; the embedding backfill downloads the
//! pinned set once into the app-data cache. fastembed's own
//! downloader is deliberately unused — this path owns resume,
//! pin verification, and progress reporting.
//!
//! Transfer contract: bytes stream into `<file>.part` (HTTP Range
//! resume when one survives), the finished part's sha256 must equal
//! the pin, and only then does an atomic rename put the file in
//! place. A transfer that drops keeps its part; a full-length sha
//! mismatch deletes the part and retries the file once from zero
//! before the pin is declared drifted. An exclusive flock on
//! `<dir>/download.lock` spans the whole run so two app windows
//! never interleave part writes.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::sha256::Sha256;

const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const TRANSFER_BUFFER: usize = 64 * 1024;

/// One pinned artifact of the model set. The pins mirror
/// scripts/build-e5.sh (the packaging-side source of truth); a unit
/// test fails the build when the two drift apart.
pub(crate) struct ModelFile {
    pub name: &'static str,
    pub remote_path: &'static str,
    pub sha256: &'static str,
    pub size_bytes: u64,
}

pub(crate) const BASE_URL: &str =
    "https://huggingface.co/intfloat/multilingual-e5-small/resolve/main";

const MODEL_FILE_NAME: &str = "model.onnx";

pub(crate) const MODEL_FILES: [ModelFile; 5] = [
    ModelFile {
        name: MODEL_FILE_NAME,
        remote_path: "onnx/model.onnx",
        sha256: "ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665",
        size_bytes: 470_268_510,
    },
    ModelFile {
        name: "tokenizer.json",
        remote_path: "tokenizer.json",
        sha256: "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
        size_bytes: 17_082_730,
    },
    ModelFile {
        name: "tokenizer_config.json",
        remote_path: "tokenizer_config.json",
        sha256: "a1d6bc8734a6f635dc158508bef000f8e2e5a759c7d92f984b2c86e5ff53425b",
        size_bytes: 443,
    },
    ModelFile {
        name: "special_tokens_map.json",
        remote_path: "special_tokens_map.json",
        sha256: "d05497f1da52c5e09554c0cd874037a083e1dc1b9cfd48034d1c717f1afc07a7",
        size_bytes: 167,
    },
    ModelFile {
        name: "config.json",
        remote_path: "config.json",
        sha256: "69137736cab8b8903a07fe8afaafdda25aac55415a12a55d1bffa9f581abf959",
        size_bytes: 655,
    },
];

/// Sum of the pinned file sizes — the byte bar's expected total,
/// derived from the pins rather than disk presence so a corrupt
/// final file still leaves the bar a real total.
pub const PINNED_TOTAL_BYTES: u64 = pinned_total_bytes();

const fn pinned_total_bytes() -> u64 {
    let mut total = 0;
    let mut i = 0;
    while i < MODEL_FILES.len() {
        total += MODEL_FILES[i].size_bytes;
        i += 1;
    }
    total
}

#[derive(Debug)]
pub enum FetchOutcome {
    AlreadyPresent,
    Fetched,
    /// Another process holds the download lock; it owns the fetch, and
    /// this window picks the result up on a later launch.
    Busy,
}

#[derive(Debug)]
pub enum FetchError {
    /// The server was unreachable, the transfer dropped, or the status
    /// was unexpected. A retained `.part` resumes on the next run.
    NetworkFailure(String),
    /// The downloaded bytes' sha256 does not match the pin.
    UpstreamChanged {
        file: &'static str,
    },
    Io(String),
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.user_message())
    }
}

impl FetchError {
    /// The plain-language copy the user reads in the job error slot —
    /// fixed vocabulary, so callers can pin it.
    pub(crate) fn user_message(&self) -> &'static str {
        match self {
            FetchError::NetworkFailure(_) => {
                "couldn't reach the server — we'll try again next launch"
            }
            FetchError::UpstreamChanged { .. } => {
                "the model file changed upstream — this app needs an update"
            }
            FetchError::Io(_) => "couldn't save the model files — check available disk space",
        }
    }

    /// Fixed code plus diagnostic for the log line (user copy comes
    /// from Display; diagnostics are fixed vocabulary, never PII).
    pub(crate) fn log_detail(&self) -> String {
        match self {
            FetchError::NetworkFailure(detail) => format!("network; {detail}"),
            FetchError::UpstreamChanged { file } => format!("upstream-changed; file={file}"),
            FetchError::Io(detail) => format!("io; {detail}"),
        }
    }
}

/// Fetch the pinned model set into `dir` unless every file is already
/// present and verified. `progress` receives absolute per-file byte
/// positions `(file name, bytes done, bytes total)`; resume offsets
/// count as done.
pub fn ensure_model(
    dir: &Path,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<FetchOutcome, FetchError> {
    ensure_files(&MODEL_FILES, BASE_URL, dir, progress)
}

pub(crate) fn ensure_files(
    files: &[ModelFile],
    base_url: &str,
    dir: &Path,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<FetchOutcome, FetchError> {
    if dir_complete(files, dir) {
        return Ok(FetchOutcome::AlreadyPresent);
    }
    std::fs::create_dir_all(dir).map_err(io_error)?;
    let _lock = match DownloadLock::acquire(dir) {
        Ok(lock) => lock,
        Err(AcquireError::Held) => return Ok(held_dir_outcome(files, dir)),
        Err(AcquireError::Io(error)) => return Err(io_error(error)),
    };
    for file in files {
        if file_present_and_verified(file, dir)? {
            // A stray part next to a verified file is debris from an
            // interrupted session for some other file order.
            let _ = std::fs::remove_file(part_path(dir, file.name));
            progress(file.name, file.size_bytes, file.size_bytes);
            continue;
        }
        download_file(file, base_url, dir, progress)?;
    }
    Ok(FetchOutcome::Fetched)
}

/// The re-check on a held lock: the holder may have finished the set
/// between this run's first completeness check and the lock attempt,
/// so a now-complete model reports as present instead of busy.
fn held_dir_outcome(files: &[ModelFile], dir: &Path) -> FetchOutcome {
    if dir_complete(files, dir) {
        FetchOutcome::AlreadyPresent
    } else {
        FetchOutcome::Busy
    }
}

/// Every file present and every sha256 equal to its pin — stricter
/// than the loader's own check so a rotted sidecar re-fetches
/// instead of loading forever.
pub fn model_complete(dir: &Path) -> bool {
    dir_complete(&MODEL_FILES, dir)
}

/// Every file present, no hashing — the cheap presence check for
/// ask-time resolution; `FastEmbedEmbedder::open` applies the hash
/// verification when it loads.
pub fn files_present(dir: &Path) -> bool {
    MODEL_FILES.iter().all(|f| dir.join(f.name).is_file())
}

pub(crate) fn dir_complete(files: &[ModelFile], dir: &Path) -> bool {
    files.iter().all(|f| {
        let path = dir.join(f.name);
        path.is_file() && file_sha256(&path).is_ok_and(|hashed| hashed == f.sha256)
    })
}

/// Cross-process fetch guard: an exclusive, non-blocking flock on
/// `<dir>/download.lock`, held for the whole ensure run. Two app
/// windows interleaving `.part` writes corrupt data (an append fd
/// follows the inode, so even a renamed file stays corrupted); the
/// kernel releases the flock when the holder dies, and the lockfile
/// is never unlinked (a re-created inode would hand later openers an
/// independent lock).
struct DownloadLock {
    _file: std::fs::File,
}

#[derive(Debug)]
enum AcquireError {
    Held,
    Io(std::io::Error),
}

impl DownloadLock {
    fn acquire(dir: &Path) -> Result<Self, AcquireError> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("download.lock"))
            .map_err(AcquireError::Io)?;
        // .mode(0o600) applies only at creation; a lockfile left by an
        // earlier run keeps its old permissions, so every acquire
        // re-tightens it to owner-only.
        if file
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .is_err()
        {
            return Err(AcquireError::Io(std::io::Error::last_os_error()));
        }
        let acquired = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
        if acquired {
            return Ok(Self { _file: file });
        }
        let error = std::io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EWOULDBLOCK) => Err(AcquireError::Held),
            _ => Err(AcquireError::Io(error)),
        }
    }
}

fn file_present_and_verified(file: &ModelFile, dir: &Path) -> Result<bool, FetchError> {
    let dest = dir.join(file.name);
    if !dest.is_file() {
        return Ok(false);
    }
    file_sha256(&dest)
        .map(|hashed| hashed == file.sha256)
        .map_err(io_error)
}

fn download_file(
    file: &ModelFile,
    base_url: &str,
    dir: &Path,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<(), FetchError> {
    match transfer_file(file, base_url, dir, progress) {
        Err(FetchError::UpstreamChanged { .. }) => {
            // Flaky-transfer corruption and a real upstream change both
            // end in a full-length sha mismatch; one from-zero retry
            // separates them. The mismatch already deleted the part,
            // and a stale dest from an earlier corrupt session must
            // not survive a second failure either.
            let _ = std::fs::remove_file(dir.join(file.name));
            transfer_file(file, base_url, dir, progress)
        }
        outcome => outcome,
    }
}

fn transfer_file(
    file: &ModelFile,
    base_url: &str,
    dir: &Path,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<(), FetchError> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(READ_TIMEOUT)
        .build();
    let url = format!("{base_url}/{}", file.remote_path);
    let part = part_path(dir, file.name);
    let mut restarts = 0u32;
    loop {
        let have: u64 = part.metadata().map(|m| m.len()).unwrap_or(0);
        let mut request = agent.get(&url);
        if have > 0 {
            request = request.set("Range", &format!("bytes={have}-"));
        }
        let response = match request.call() {
            Ok(response) => response,
            Err(ureq::Error::Status(416, response)) => {
                // The part already covers the whole file when its length
                // equals the advertised total — a crash between transfer
                // end and verification. Anything else restarts fresh.
                if let Some(total) = content_range_total(response.header("Content-Range")) {
                    if have == total {
                        progress(file.name, have, total);
                        break;
                    }
                }
                restarts = bump_restarts(restarts)?;
                let _ = std::fs::remove_file(&part);
                continue;
            }
            Err(ureq::Error::Status(status, _)) => {
                return Err(FetchError::NetworkFailure(format!("http status {status}")))
            }
            Err(ureq::Error::Transport(transport)) => Err(FetchError::NetworkFailure(format!(
                // The transport's full Display embeds the failing URL,
                // which after a HF redirect is a signed CDN link — the
                // fixed kind vocabulary is all that may reach the log.
                "transport: {}",
                transport.kind()
            )))?,
        };
        match response.status() {
            206 => {
                let Some(total) = content_range_total(response.header("Content-Range")) else {
                    return Err(FetchError::NetworkFailure(
                        "206 response without Content-Range".to_string(),
                    ));
                };
                if have > total {
                    // The part outgrew the upstream file — stale bytes.
                    restarts = bump_restarts(restarts)?;
                    let _ = std::fs::remove_file(&part);
                    continue;
                }
                stream_to_part(response, &part, have, total, false, file, progress)?;
            }
            200 => {
                // A 200 with a part on disk means the server ignored the
                // Range (or the part is longer than the file): this body
                // replaces the part from zero.
                let total = response
                    .header("Content-Length")
                    .and_then(|value| value.trim().parse::<u64>().ok())
                    .unwrap_or(file.size_bytes);
                stream_to_part(response, &part, 0, total, true, file, progress)?;
            }
            status => return Err(FetchError::NetworkFailure(format!("http status {status}"))),
        }
        break;
    }
    verify_and_rename(file, dir)
}

/// Bound the restart loop: each restart deletes the part, so a healthy
/// server terminates the loop on the following request; a pathological
/// one (206 without a Range sent, endless 416s) must not spin.
fn bump_restarts(restarts: u32) -> Result<u32, FetchError> {
    if restarts >= 3 {
        return Err(FetchError::NetworkFailure("restart loop".to_string()));
    }
    Ok(restarts + 1)
}

#[allow(clippy::too_many_arguments)]
fn stream_to_part(
    response: ureq::Response,
    part: &Path,
    start: u64,
    total: u64,
    truncate: bool,
    file: &ModelFile,
    progress: &mut dyn FnMut(&str, u64, u64),
) -> Result<(), FetchError> {
    let mut out = if truncate {
        std::fs::File::create(part).map_err(io_error)?
    } else {
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(part)
            .map_err(io_error)?
    };
    let mut reader = response.into_reader();
    let mut buffer = vec![0u8; TRANSFER_BUFFER];
    let mut done = start;
    progress(file.name, done, total);
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                out.write_all(&buffer[..n]).map_err(io_error)?;
                done += n as u64;
                progress(file.name, done, total);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err(FetchError::NetworkFailure(
                    "dropped mid-transfer".to_string(),
                ))
            }
        }
    }
    if done < total {
        // The server closed early against its own declared length; the
        // part stays for the next run's Range resume.
        return Err(FetchError::NetworkFailure(
            "dropped mid-transfer".to_string(),
        ));
    }
    out.sync_all().map_err(io_error)?;
    Ok(())
}

fn verify_and_rename(file: &ModelFile, dir: &Path) -> Result<(), FetchError> {
    let part = part_path(dir, file.name);
    let hashed = file_sha256(&part).map_err(io_error)?;
    if hashed != file.sha256 {
        // Bytes that fail the pin must not survive as resume state —
        // the next run re-downloads this file from zero.
        let _ = std::fs::remove_file(&part);
        return Err(FetchError::UpstreamChanged { file: file.name });
    }
    std::fs::rename(&part, dir.join(file.name)).map_err(io_error)?;
    Ok(())
}

fn part_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.part"))
}

/// `Content-Range: bytes <start>-<end>/<total>` and the unsatisfied
/// form `bytes */<total>` share the total after the slash.
fn content_range_total(content_range: Option<&str>) -> Option<u64> {
    let total = content_range?.rsplit('/').next()?.trim();
    total.parse().ok()
}

fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.hex())
}

fn io_error(error: std::io::Error) -> FetchError {
    FetchError::Io(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    struct RawResponse {
        status_line: &'static str,
        headers: String,
        body: Vec<u8>,
        /// Write only this many body bytes, then close mid-transfer.
        drop_after: Option<usize>,
    }

    struct RecordedRequest {
        path: String,
        range: Option<String>,
    }

    /// std-only fake file server on the testhttp pattern: every fully
    /// read GET is answered from the closure; requests are recorded so
    /// tests can assert on the Range headers actually sent.
    fn spawn_file_server<F>(respond: F) -> (u16, Arc<Mutex<Vec<RecordedRequest>>>)
    where
        F: Fn(&str, Option<&str>) -> RawResponse + Send + Sync + 'static,
    {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake file server");
        let port = listener.local_addr().expect("server addr").port();
        let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::default();
        let respond = Arc::new(respond);
        let recorder = Arc::clone(&recorded);
        std::thread::spawn(move || loop {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let respond = Arc::clone(&respond);
            let recorder = Arc::clone(&recorder);
            let _ = std::thread::Builder::new().spawn(move || {
                handle_connection(stream, respond, recorder);
            });
        });
        (port, recorded)
    }

    fn handle_connection<F>(
        mut stream: std::net::TcpStream,
        respond: Arc<F>,
        recorder: Arc<Mutex<Vec<RecordedRequest>>>,
    ) where
        F: Fn(&str, Option<&str>) -> RawResponse,
    {
        let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
        let Ok(sock) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(sock);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let path = request_line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let mut range = None;
        loop {
            let mut header = String::new();
            match reader.read_line(&mut header) {
                Ok(0) => return,
                Ok(_) if header.trim_end().is_empty() => break,
                Ok(_) => {
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("range") {
                            range = Some(value.trim().to_string());
                        }
                    }
                }
                Err(_) => return,
            }
        }
        recorder.lock().unwrap().push(RecordedRequest {
            path: path.clone(),
            range: range.clone(),
        });
        let response = respond(&path, range.as_deref());
        let header_block = format!(
            "{}\r\n{}\r\nConnection: close\r\n\r\n",
            response.status_line, response.headers
        );
        let _ = stream.write_all(header_block.as_bytes());
        let body = match response.drop_after {
            Some(cut) => &response.body[..cut.min(response.body.len())],
            None => &response.body[..],
        };
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    fn sha256_hex(bytes: &[u8]) -> &'static str {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Box::leak(hasher.hex().into_boxed_str())
    }

    /// Three-file pin set with multi-chunk model bytes so the transfer
    /// loop exercises its 64 KiB buffering.
    fn tiny_pins() -> (Vec<ModelFile>, Vec<(&'static str, Vec<u8>)>) {
        let mut model = Vec::with_capacity(150_000);
        for i in 0..150_000u32 {
            model.push((i % 251) as u8);
        }
        let tokenizer = b"{\"model\":\"xlm-roberta\"}".to_vec();
        let config = b"{\"model_type\":\"xlm-roberta\"}".to_vec();
        let bodies = vec![
            ("model.onnx", model),
            ("tokenizer.json", tokenizer),
            ("config.json", config),
        ];
        let files = bodies
            .iter()
            .map(|(name, bytes)| ModelFile {
                name,
                remote_path: match *name {
                    "model.onnx" => "onnx/model.onnx",
                    other => other,
                },
                sha256: sha256_hex(bytes),
                size_bytes: bytes.len() as u64,
            })
            .collect();
        (files, bodies)
    }

    fn ok_response(body: &[u8]) -> RawResponse {
        RawResponse {
            status_line: "HTTP/1.1 200 OK",
            headers: format!("Content-Length: {}", body.len()),
            body: body.to_vec(),
            drop_after: None,
        }
    }

    fn partial_response(body: &[u8], start: usize, total: usize) -> RawResponse {
        let remainder = &body[start..];
        RawResponse {
            status_line: "HTTP/1.1 206 Partial Content",
            headers: format!(
                "Content-Length: {}\r\nContent-Range: bytes {}-{}/{}",
                remainder.len(),
                start,
                total - 1,
                total
            ),
            body: remainder.to_vec(),
            drop_after: None,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "anymatter-e5-fetch-{name}-{}-{}",
            std::process::id(),
            std::thread::current().name().unwrap_or("t")
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn base_url(port: u16) -> String {
        format!("http://127.0.0.1:{port}")
    }

    /// Serve each file's body; Range requests get the remainder, and
    /// the served bytes come from the shared bodies so tests can vary
    /// them per call.
    fn serve_bodies(bodies: &[(&'static str, Vec<u8>)]) -> (u16, Arc<Mutex<Vec<RecordedRequest>>>) {
        let bodies: Vec<(&'static str, Vec<u8>)> = bodies.to_vec();
        spawn_file_server(move |path, range| {
            let Some((_, body)) = bodies.iter().find(|(name, _)| path.ends_with(name)) else {
                return RawResponse {
                    status_line: "HTTP/1.1 404 Not Found",
                    headers: "Content-Length: 0".to_string(),
                    body: Vec::new(),
                    drop_after: None,
                };
            };
            match range.and_then(|r| r.strip_prefix("bytes=").and_then(|n| n.split('-').next())) {
                Some(start) => match start.parse::<usize>() {
                    Ok(start) if start <= body.len() => partial_response(body, start, body.len()),
                    _ => RawResponse {
                        status_line: "HTTP/1.1 416 Range Not Satisfiable",
                        headers: format!("Content-Range: bytes */{}", body.len()),
                        body: Vec::new(),
                        drop_after: None,
                    },
                },
                None => ok_response(body),
            }
        })
    }

    #[test]
    fn fresh_fetch_downloads_all_files() {
        let (files, bodies) = tiny_pins();
        let (port, recorded) = serve_bodies(&bodies);
        let dir = scratch("fresh");
        let mut seen = Vec::new();
        let outcome = ensure_files(&files, &base_url(port), &dir, &mut |name, done, total| {
            seen.push((name.to_string(), done, total));
        })
        .unwrap();
        assert!(matches!(outcome, FetchOutcome::Fetched));
        for (name, body) in &bodies {
            assert_eq!(&std::fs::read(dir.join(name)).unwrap(), body, "file {name}");
            assert!(!dir.join(format!("{name}.part")).exists());
        }
        let requests = recorded.lock().unwrap();
        assert_eq!(
            requests.len(),
            3,
            "one GET per file, no Range on a fresh fetch"
        );
        assert!(requests.iter().all(|r| r.range.is_none()));
        // Progress reached each file's total at least once.
        for (name, body) in &bodies {
            assert!(seen.iter().any(|(n, done, total)| n == name
                && *done == *total
                && *total == body.len() as u64));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn complete_dir_returns_already_present_without_network() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("complete");
        for (name, body) in &bodies {
            std::fs::write(dir.join(name), body).unwrap();
        }
        // A port with nothing listening: any request would fail the
        // test through NetworkFailure.
        let dead = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let outcome = ensure_files(&files, &base_url(dead_port), &dir, &mut |_, _, _| {}).unwrap();
        assert!(matches!(outcome, FetchOutcome::AlreadyPresent));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resume_appends_from_part_with_range_header() {
        let (files, bodies) = tiny_pins();
        let (model_name, model_body) = (&bodies[0].0, &bodies[0].1);
        let dir = scratch("resume");
        std::fs::write(dir.join(format!("{model_name}.part")), &model_body[..100]).unwrap();
        let (port, recorded) = serve_bodies(&bodies);
        ensure_files(&files, &base_url(port), &dir, &mut |_, _, _| {}).unwrap();
        assert_eq!(std::fs::read(dir.join(model_name)).unwrap(), *model_body);
        let requests = recorded.lock().unwrap();
        let model_request = requests
            .iter()
            .find(|r| r.path.ends_with("onnx/model.onnx"))
            .expect("model fetched");
        assert_eq!(model_request.range.as_deref(), Some("bytes=100-"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn server_ignoring_range_restarts_from_zero() {
        let (files, bodies) = tiny_pins();
        let (model_name, model_body) = (bodies[0].0, bodies[0].1.clone());
        let dir = scratch("ignored-range");
        // Stale prefix bytes that must not survive into the final file.
        std::fs::write(dir.join(format!("{model_name}.part")), b"STALE!").unwrap();
        let (port, _recorded) = spawn_file_server(move |path, range| {
            let server_bodies = bodies.clone();
            let Some((_, body)) = server_bodies.iter().find(|(name, _)| path.ends_with(name))
            else {
                panic!("unexpected path {path}");
            };
            if path.ends_with("onnx/model.onnx") {
                // Range was sent (a part exists) but is ignored.
                assert!(range.is_some(), "client must attempt resume");
            }
            ok_response(body)
        });
        ensure_files(&files, &base_url(port), &dir, &mut |_, _, _| {}).unwrap();
        assert_eq!(
            std::fs::read(dir.join(model_name)).unwrap(),
            model_body,
            "final file is the server body from zero, no stale prefix"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn part_longer_than_remote_total_restarts_fresh() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("oversized-part");
        let oversized: Vec<u8> = vec![7u8; 4096];
        std::fs::write(dir.join("model.onnx.part"), &oversized).unwrap();
        let model_body = bodies[0].1.clone();
        let tokenizer_body = bodies[1].1.clone();
        let config_body = bodies[2].1.clone();
        let (port, recorded) = spawn_file_server(move |path, range| {
            if path.ends_with("tokenizer.json") {
                return ok_response(&tokenizer_body);
            }
            if path.ends_with("config.json") {
                return ok_response(&config_body);
            }
            assert!(path.ends_with("onnx/model.onnx"));
            if range.is_some() {
                // Total smaller than the 4096-byte part: unsatisfiable.
                RawResponse {
                    status_line: "HTTP/1.1 416 Range Not Satisfiable",
                    headers: "Content-Range: bytes */100".to_string(),
                    body: Vec::new(),
                    drop_after: None,
                }
            } else {
                ok_response(&model_body)
            }
        });
        ensure_files(&files, &base_url(port), &dir, &mut |_, _, _| {}).unwrap();
        assert_eq!(std::fs::read(dir.join("model.onnx")).unwrap(), bodies[0].1);
        let requests = recorded.lock().unwrap();
        let model_requests: Vec<_> = requests
            .iter()
            .filter(|r| r.path.ends_with("onnx/model.onnx"))
            .collect();
        assert_eq!(
            model_requests.len(),
            2,
            "resume attempt, then a fresh restart"
        );
        assert!(model_requests[0].range.is_some());
        assert!(model_requests[1].range.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn part_longer_than_206_total_restarts_fresh() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("oversized-206");
        std::fs::write(dir.join("model.onnx.part"), vec![7u8; 4096]).unwrap();
        let model_body = bodies[0].1.clone();
        let served_body = model_body.clone();
        let tokenizer_body = bodies[1].1.clone();
        let config_body = bodies[2].1.clone();
        let (port, recorded) = spawn_file_server(move |path, range| {
            if path.ends_with("tokenizer.json") {
                return ok_response(&tokenizer_body);
            }
            if path.ends_with("config.json") {
                return ok_response(&config_body);
            }
            assert!(path.ends_with("onnx/model.onnx"));
            if range.is_some() {
                // A lying 206 whose advertised total is smaller than
                // the part already on disk.
                partial_response(&served_body, 0, 100)
            } else {
                ok_response(&served_body)
            }
        });
        ensure_files(&files, &base_url(port), &dir, &mut |_, _, _| {}).unwrap();
        assert_eq!(std::fs::read(dir.join("model.onnx")).unwrap(), model_body);
        let requests = recorded.lock().unwrap();
        let model_requests: Vec<_> = requests
            .iter()
            .filter(|r| r.path.ends_with("onnx/model.onnx"))
            .collect();
        assert_eq!(model_requests.len(), 2);
        assert!(
            model_requests[1].range.is_none(),
            "restart drops the stale part"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sha_mismatch_retries_once_from_zero_and_recovers() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("mismatch-retry");
        let mut wrong = bodies[0].1.clone();
        let last = wrong.len() - 1;
        wrong[last] = wrong[last].wrapping_add(1);
        let good = bodies[0].1.clone();
        let tokenizer = bodies[1].clone();
        let config = bodies[2].clone();
        let attempts = Arc::new(Mutex::new(0u32));
        let (port, recorded) = spawn_file_server(move |path, _| {
            if path.ends_with("tokenizer.json") {
                return ok_response(&tokenizer.1);
            }
            if path.ends_with("config.json") {
                return ok_response(&config.1);
            }
            assert!(path.ends_with("onnx/model.onnx"));
            let mut attempts = attempts.lock().unwrap();
            *attempts += 1;
            // First attempt corrupt, retry honest.
            if *attempts == 1 {
                ok_response(&wrong)
            } else {
                ok_response(&good)
            }
        });
        let outcome = ensure_files(&files, &base_url(port), &dir, &mut |_, _, _| {}).unwrap();
        assert!(matches!(outcome, FetchOutcome::Fetched), "{outcome:?}");
        assert_eq!(std::fs::read(dir.join("model.onnx")).unwrap(), bodies[0].1);
        let requests = recorded.lock().unwrap();
        let model_requests: Vec<_> = requests
            .iter()
            .filter(|r| r.path.ends_with("onnx/model.onnx"))
            .collect();
        assert_eq!(model_requests.len(), 2, "exactly one from-zero retry");
        assert!(
            model_requests.iter().all(|r| r.range.is_none()),
            "the retry re-downloads from zero"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sha_mismatch_reports_upstream_changed_and_next_run_starts_fresh() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("mismatch");
        // Every serving: the model's bytes with the last byte flipped,
        // so length matches but the sha cannot — even the from-zero
        // retry must fail before the pin is declared drifted.
        let mut wrong = bodies[0].1.clone();
        let last = wrong.len() - 1;
        wrong[last] = wrong[last].wrapping_add(1);
        let good_port = {
            let good = bodies.clone();
            let (port, _) = serve_bodies(&good);
            port
        };
        let wrong_port = {
            let wrong = wrong.clone();
            let tokenizer = bodies[1].clone();
            let config = bodies[2].clone();
            let (port, recorded) = spawn_file_server(move |path, _| {
                if path.ends_with("onnx/model.onnx") {
                    ok_response(&wrong)
                } else if path.ends_with("tokenizer.json") {
                    ok_response(&tokenizer.1)
                } else {
                    ok_response(&config.1)
                }
            });
            (port, recorded)
        };

        let error =
            ensure_files(&files, &base_url(wrong_port.0), &dir, &mut |_, _, _| {}).unwrap_err();
        let FetchError::UpstreamChanged { file } = error else {
            panic!("expected UpstreamChanged, got {error:?}");
        };
        assert_eq!(file, "model.onnx");
        let model_gets = wrong_port
            .1
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.ends_with("onnx/model.onnx"))
            .count();
        assert_eq!(
            model_gets, 2,
            "the mismatch retried once from zero before declaring the pin drifted"
        );
        assert!(
            !dir.join("model.onnx").exists() && !dir.join("model.onnx.part").exists(),
            "no partial may masquerade as complete state"
        );

        // Next run against the honest server succeeds, and the model
        // request carries no Range — the poisoned part is gone.
        ensure_files(&files, &base_url(good_port), &dir, &mut |_, _, _| {}).unwrap();
        for (name, body) in &bodies {
            assert_eq!(std::fs::read(dir.join(name)).unwrap(), *body);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn held_download_lock_returns_busy_without_writes() {
        let (files, _bodies) = tiny_pins();
        let dir = scratch("locked");
        let _held = DownloadLock::acquire(&dir).expect("test process holds the lock");
        // Nothing listens: a busy outcome must be decided before any
        // network attempt.
        let dead = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let outcome = ensure_files(&files, &base_url(dead_port), &dir, &mut |_, _, _| {}).unwrap();
        assert!(matches!(outcome, FetchOutcome::Busy), "{outcome:?}");
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["download.lock".to_string()],
            "no part or dest writes while another window owns the fetch"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn held_lock_with_a_complete_dir_returns_already_present() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("locked-complete");
        let _held = DownloadLock::acquire(&dir).expect("test process holds the lock");
        for (name, body) in &bodies {
            std::fs::write(dir.join(name), body).unwrap();
        }
        // Nothing listens: the finished set must resolve without a
        // network attempt even while the lock is still held.
        let dead = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let outcome = ensure_files(&files, &base_url(dead_port), &dir, &mut |_, _, _| {}).unwrap();
        assert!(
            matches!(outcome, FetchOutcome::AlreadyPresent),
            "{outcome:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn held_lock_recheck_reports_a_set_completed_by_the_holder() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("locked-recheck");
        let _held = DownloadLock::acquire(&dir).expect("test process holds the lock");
        // The first check ran against an empty dir; the holder then
        // finished writing the set before the re-check.
        assert!(matches!(held_dir_outcome(&files, &dir), FetchOutcome::Busy));
        for (name, body) in &bodies {
            std::fs::write(dir.join(name), body).unwrap();
        }
        assert!(matches!(
            held_dir_outcome(&files, &dir),
            FetchOutcome::AlreadyPresent
        ));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn connection_drop_mid_transfer_keeps_part_for_resume() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("dropped");
        let full = bodies[0].1.clone();
        let port = {
            let tokenizer = bodies[1].clone();
            let config = bodies[2].clone();
            let dropped_body = full.clone();
            let (port, _) = spawn_file_server(move |path, _| {
                if path.ends_with("onnx/model.onnx") {
                    // Declares the full length, delivers a third, then
                    // the connection dies.
                    RawResponse {
                        status_line: "HTTP/1.1 200 OK",
                        headers: format!("Content-Length: {}", dropped_body.len()),
                        body: dropped_body.clone(),
                        drop_after: Some(dropped_body.len() / 3),
                    }
                } else if path.ends_with("tokenizer.json") {
                    ok_response(&tokenizer.1)
                } else {
                    ok_response(&config.1)
                }
            });
            port
        };
        let error = ensure_files(&files, &base_url(port), &dir, &mut |_, _, _| {}).unwrap_err();
        assert!(matches!(error, FetchError::NetworkFailure(_)), "{error:?}");
        let part = std::fs::read(dir.join("model.onnx.part")).unwrap();
        assert_eq!(
            part,
            &full[..full.len() / 3],
            "the delivered bytes survive for resume"
        );
        assert!(!dir.join("model.onnx").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn connection_refused_is_network_failure() {
        let (files, _) = tiny_pins();
        let dir = scratch("refused");
        let dead = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let error =
            ensure_files(&files, &base_url(dead_port), &dir, &mut |_, _, _| {}).unwrap_err();
        assert!(matches!(error, FetchError::NetworkFailure(_)), "{error:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dir_complete_requires_every_file_and_every_pin() {
        let (files, bodies) = tiny_pins();
        let dir = scratch("complete-check");
        assert!(!dir_complete(&files, &dir));
        for (name, body) in &bodies {
            std::fs::write(dir.join(name), body).unwrap();
        }
        assert!(dir_complete(&files, &dir));
        std::fs::remove_file(dir.join("config.json")).unwrap();
        assert!(!dir_complete(&files, &dir));
        std::fs::write(dir.join("config.json"), &bodies[2].1).unwrap();
        for tamper_index in [0, 1] {
            let mut tampered = bodies[tamper_index].1.clone();
            let last = tampered.len() - 1;
            tampered[last] = tampered[last].wrapping_add(1);
            std::fs::write(dir.join(bodies[tamper_index].0), &tampered).unwrap();
            assert!(
                !dir_complete(&files, &dir),
                "{} sha drives completeness",
                bodies[tamper_index].0
            );
            std::fs::write(dir.join(bodies[tamper_index].0), &bodies[tamper_index].1).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pinned_total_is_the_sum_of_the_file_pins() {
        let sum: u64 = MODEL_FILES.iter().map(|f| f.size_bytes).sum();
        assert_eq!(PINNED_TOTAL_BYTES, sum);
    }

    #[test]
    fn pins_match_build_e5_script() {
        let script = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/build-e5.sh"
        ))
        .expect("scripts/build-e5.sh readable from the crate");
        let script_pin = |variable: &str| -> String {
            // Anchor to the line start: CONFIG_SHA256 is a substring
            // of TOKENIZER_CONFIG_SHA256 in the script.
            let key = format!("\n{variable}=\"");
            let after_key = script
                .split_once(&key)
                .unwrap_or_else(|| panic!("{variable} missing from build-e5.sh"))
                .1;
            after_key
                .split_once('"')
                .unwrap_or_else(|| panic!("{variable} value unterminated"))
                .0
                .to_string()
        };
        assert_eq!(script_pin("BASE_URL"), BASE_URL);
        let pins: &[(&str, &str)] = &[
            ("MODEL_SHA256", MODEL_FILES[0].sha256),
            ("TOKENIZER_SHA256", MODEL_FILES[1].sha256),
            ("TOKENIZER_CONFIG_SHA256", MODEL_FILES[2].sha256),
            ("SPECIAL_TOKENS_SHA256", MODEL_FILES[3].sha256),
            ("CONFIG_SHA256", MODEL_FILES[4].sha256),
        ];
        for (variable, pinned) in pins {
            assert_eq!(
                &script_pin(variable),
                pinned,
                "fetch.rs pin drifted from build-e5.sh ({variable})"
            );
        }
    }
}
