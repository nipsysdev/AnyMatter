//! .emlx path resolution for a mirrored message: map an account UUID,
//! decoded mailbox path, and `messages.ROWID` onto the file Apple
//! Mail materialized under the V-store. Probing only — no mutation,
//! and never logs (paths carry account UUIDs and mailbox names).

#![allow(dead_code)] // no callers until the body-reading pipeline lands

use std::path::{Path, PathBuf};

/// Path of the message file on disk: `<rowid>.emlx` or
/// `.partial.emlx`, whichever exists. None when the mailbox dir, its
/// Data dir, or the file is absent (never downloaded / EWS account).
pub(crate) fn resolve_message_file(
    mail_root: &Path,
    account_uuid: &str,
    mailbox_path: &str,
    mail_rowid: i64,
) -> Option<PathBuf> {
    let segments: Vec<&str> = mailbox_path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }
    let mut mbox = mail_root.join(account_uuid);
    for seg in segments {
        mbox.push(format!("{seg}.mbox"));
    }
    let data = mailbox_data_dir(&mbox)?;
    let messages = messages_dir(&data, mail_rowid);
    let plain = messages.join(format!("{mail_rowid}.emlx"));
    if plain.is_file() {
        return Some(plain);
    }
    let partial = messages.join(format!("{mail_rowid}.partial.emlx"));
    partial.is_file().then_some(partial)
}

/// The `<MailboxID-UUID>` level is not derivable from the database —
/// it comes from the mbox's Info.plist and exists only once Mail has
/// materialized the mailbox — so discover it as the first child of
/// the innermost .mbox that holds a `Data` dir.
fn mailbox_data_dir(mbox: &Path) -> Option<PathBuf> {
    std::fs::read_dir(mbox)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|child| child.join("Data").is_dir())
        .map(|child| child.join("Data"))
}

/// `Data/<shards>/Messages` for the rowid, creating nothing.
fn messages_dir(data: &Path, rowid: i64) -> PathBuf {
    let mut dir = data.to_path_buf();
    let shard = shard_prefix(rowid);
    if !shard.is_empty() {
        for part in shard.split('/') {
            dir.push(part);
        }
    }
    dir.push("Messages");
    dir
}

/// Shard dirs bucket the rowid by thousands; the dir names are the
/// digits of `rowid / 1000` in reverse order, one dir per digit:
/// 999 → none, 7123 → `7`, 10500 → `0/1`, 12345 → `2/1`.
fn shard_prefix(rowid: i64) -> String {
    if rowid < 1000 {
        return String::new();
    }
    (rowid / 1000)
        .to_string()
        .chars()
        .rev()
        .map(|d| d.to_string())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    /// Clock granularity on macOS is ~1µs, so pid+nanos alone collides
    /// when parallel test threads grab scratch dirs in the same tick —
    /// an atomic counter keeps every dir unique.
    static SCRATCH_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn scratch(tag: &str) -> PathBuf {
        let seq = SCRATCH_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "anymatter-emlx-path-{tag}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_message(
        mail_root: &Path,
        account: &str,
        mailbox_path: &str,
        rowid: i64,
        partial: bool,
    ) -> PathBuf {
        let mut mbox = mail_root.join(account);
        for seg in mailbox_path.split('/').filter(|s| !s.is_empty()) {
            mbox.push(format!("{seg}.mbox"));
        }
        let mut messages = mbox
            .join("11111111-2222-3333-4444-555555555555")
            .join("Data");
        for part in shard_prefix(rowid).split('/').filter(|p| !p.is_empty()) {
            messages = messages.join(part);
        }
        messages = messages.join("Messages");
        fs::create_dir_all(&messages).unwrap();
        let name = if partial {
            format!("{rowid}.partial.emlx")
        } else {
            format!("{rowid}.emlx")
        };
        let file = messages.join(name);
        fs::write(&file, b"fixture").unwrap();
        file
    }

    #[test]
    fn shard_prefix_pins() {
        assert_eq!(shard_prefix(-5), "");
        assert_eq!(shard_prefix(42), "");
        assert_eq!(shard_prefix(999), "");
        assert_eq!(shard_prefix(1000), "1");
        assert_eq!(shard_prefix(1999), "1");
        assert_eq!(shard_prefix(7123), "7");
        assert_eq!(shard_prefix(10500), "0/1");
        assert_eq!(shard_prefix(11500), "1/1");
        assert_eq!(shard_prefix(12345), "2/1");
    }

    #[test]
    fn resolves_rows_in_each_shard_shape() {
        let root = scratch("shards");
        for rowid in [42, 7123, 10500, 11500] {
            let file = write_message(&root, "ACCT", "INBOX", rowid, false);
            assert_eq!(
                resolve_message_file(&root, "ACCT", "INBOX", rowid),
                Some(file)
            );
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn nested_mailbox_path_resolves_through_mboxes() {
        let root = scratch("nested");
        let file = write_message(&root, "ACCT", "Work/Projects", 42, false);
        assert_eq!(
            resolve_message_file(&root, "ACCT", "Work/Projects", 42),
            Some(file)
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn partial_emlx_fallback_when_plain_absent() {
        let root = scratch("partial");
        let file = write_message(&root, "ACCT", "INBOX", 42, true);
        assert_eq!(resolve_message_file(&root, "ACCT", "INBOX", 42), Some(file));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn plain_emlx_preferred_when_both_exist() {
        let root = scratch("both");
        let plain = write_message(&root, "ACCT", "INBOX", 42, false);
        write_message(&root, "ACCT", "INBOX", 42, true);
        assert_eq!(
            resolve_message_file(&root, "ACCT", "INBOX", 42),
            Some(plain)
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_data_dir_is_none() {
        let root = scratch("no-data");
        fs::create_dir_all(root.join("ACCT").join("INBOX.mbox").join("MID")).unwrap();
        assert_eq!(resolve_message_file(&root, "ACCT", "INBOX", 42), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn missing_mailbox_dir_is_none() {
        let root = scratch("no-mbox");
        fs::create_dir_all(root.join("ACCT")).unwrap();
        assert_eq!(resolve_message_file(&root, "ACCT", "INBOX", 42), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn empty_mailbox_path_is_none() {
        let root = scratch("no-path");
        assert_eq!(resolve_message_file(&root, "ACCT", "", 42), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn negative_rowid_is_none_without_panicking() {
        let root = scratch("negative");
        write_message(&root, "ACCT", "INBOX", 42, false);
        assert_eq!(resolve_message_file(&root, "ACCT", "INBOX", -5), None);
        fs::remove_dir_all(&root).unwrap();
    }
}
