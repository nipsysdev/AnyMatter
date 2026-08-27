fn main() {
    match anymatter_lib::ingest::probe_live() {
        Ok(stats) => println!(
            "messages={} mailboxes={} conversations={} addresses={} last_sync_unix_ms={}",
            stats.message_count,
            stats.mailbox_count,
            stats.conversation_count,
            stats.address_count,
            stats.last_sync_unix_ms
        ),
        Err(e) => {
            eprintln!("envelope probe failed: {e}");
            std::process::exit(1);
        }
    }
}
