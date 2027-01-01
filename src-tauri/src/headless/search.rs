use serde::Serialize;

use crate::store::now_unix_ms;
use crate::store::Store;

#[derive(Debug, Serialize)]
pub struct SearchMailDoc {
    pub schema_version: u32,
    pub hits: Vec<crate::store::search::SearchHit>,
}

pub fn search_mail(store: &Store, terms: &str, limit: u32) -> Result<SearchMailDoc, String> {
    if store.ensure_open(now_unix_ms()).is_err() {
        return Err("store inactive".to_string());
    }
    let hits = store
        .with_conn(|conn| crate::store::search::search_messages(conn, terms, limit))
        .ok_or("store inactive")?
        .map_err(|_| "search failed".to_string())?;
    Ok(SearchMailDoc {
        schema_version: 1,
        hits,
    })
}
