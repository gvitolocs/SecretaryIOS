//! Sections of an album (2027-01-02): a name on some of its pictures, such as "Pokopia Camera".
//!
//! A section lives on the album's own rows (`album_items.section`), so a picture can be in one section of one
//! album and in another of the next, and leaves it with the album. There is nothing to create or delete: a
//! section exists while a picture carries its name. `PUT albums/{id}/section {item_ids, section}` sets it
//! (`null` or "" takes the pictures out), `GET albums/{id}` names the sections with their counts,
//! `GET items?album=&section=` lists one, and a share link's page shows them under their names.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::put;
use axum::{Json, Router};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::db::{self, now_str};
use crate::http::{ApiError, ApiResult};
use crate::ingest::Library;

/// Characters in a section's name.
const MAX_NAME: usize = 80;
/// Pictures in one request.
const MAX_ITEMS: usize = 500;

/// A section of an album with its visible pictures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub title: String,
    pub count: i64,
}

pub fn routes() -> Router<Library> {
    Router::new().route("/v1/media/albums/{id}/section", put(set))
}

pub(crate) fn migrate(c: &Connection) -> rusqlite::Result<()> {
    let has = c
        .prepare("SELECT 1 FROM pragma_table_info('album_items') WHERE name = 'section'")?
        .exists([])?;
    if !has {
        c.execute("ALTER TABLE album_items ADD COLUMN section TEXT", [])?;
    }
    Ok(())
}

/// The sections of an album by name, without the ones whose pictures are all trashed or hidden.
pub fn of_album(c: &Connection, album_id: &str) -> rusqlite::Result<Vec<Section>> {
    c.prepare_cached(
        "SELECT ai.section, COUNT(*) FROM album_items ai JOIN items i ON i.id = ai.item_id \
         WHERE ai.album_id = ?1 AND ai.section IS NOT NULL AND i.trashed_at IS NULL AND i.hidden = 0 \
         GROUP BY ai.section ORDER BY ai.section COLLATE NOCASE, ai.section",
    )?
    .query_map([album_id], |r| {
        Ok(Section {
            title: r.get(0)?,
            count: r.get(1)?,
        })
    })?
    .collect()
}

/// A section's name as it is stored: spaces trimmed and folded; `None` for no section.
fn clean_name(name: Option<&str>) -> Result<Option<String>, &'static str> {
    let name = name
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if name.chars().count() > MAX_NAME {
        return Err("section must be at most 80 characters");
    }
    Ok((!name.is_empty()).then_some(name))
}

#[derive(Deserialize)]
struct Req {
    item_ids: Vec<String>,
    section: Option<String>,
}

async fn set(
    State(lib): State<Library>,
    Path(id): Path<String>,
    Json(r): Json<Req>,
) -> ApiResult<Json<Value>> {
    let bad = |m: &str| ApiError(StatusCode::BAD_REQUEST, m.into());
    if r.item_ids.is_empty() || r.item_ids.len() > MAX_ITEMS {
        return Err(bad("item_ids must name 1 to 500 items"));
    }
    let name = clean_name(r.section.as_deref()).map_err(bad)?;
    let out = lib
        .db
        .call(move |c| {
            let tx = c.transaction()?;
            if db::get_album(&tx, &id)?.is_none() {
                return Ok(None);
            }
            // "pokopia camera" joins "Pokopia Camera" instead of making a second one.
            let name = match name {
                Some(n) => Some(
                    tx.query_row(
                        "SELECT section FROM album_items WHERE album_id = ?1 AND section = ?2 COLLATE NOCASE LIMIT 1",
                        params![id, n],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .unwrap_or(n),
                ),
                None => None,
            };
            let mut changed = 0;
            for item in &r.item_ids {
                changed += tx.execute(
                    "UPDATE album_items SET section = ?3 WHERE album_id = ?1 AND item_id = ?2 AND section IS NOT ?3",
                    params![id, item, name],
                )?;
            }
            if changed > 0 {
                tx.execute(
                    "UPDATE albums SET updated_at = ?2 WHERE id = ?1",
                    params![id, now_str()],
                )?;
            }
            let sections = of_album(&tx, &id)?;
            tx.commit()?;
            Ok(Some((changed, sections)))
        })
        .await?;
    let (changed, sections) =
        out.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such album".into()))?;
    Ok(Json(json!({ "changed": changed, "sections": sections })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(
            clean_name(Some("  Pokopia   Camera ")),
            Ok(Some("Pokopia Camera".into()))
        );
        assert_eq!(clean_name(Some("  ")), Ok(None));
        assert_eq!(clean_name(None), Ok(None));
        assert!(clean_name(Some(&"å".repeat(80))).is_ok());
        assert!(clean_name(Some(&"a".repeat(81))).is_err());
    }
}
