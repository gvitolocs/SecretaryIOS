//! The `film` object of the answers that list or give a film, and `GET /v1/media/series`
//! (`series.rs`): the contract the Theater app is written against. It is worked out from the stored
//! title as the answer is made, so a file needs nothing but its name.

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use lucina_media::config::Config;
use lucina_media::ingest::{self, Library};
use lucina_media::{http, store};
use rusqlite::params;
use serde_json::{json, Value};
use std::path::Path;
use tower::ServiceExt;

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn setup(series_file: Option<&Path>) -> (tempfile::TempDir, Library, Router) {
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = Config::for_dirs(tmp.path().join("data"), tmp.path().join("store"));
    cfg.quiet_start = 0;
    cfg.quiet_end = 0;
    cfg.upstream_key = Some(KEY.into());
    cfg.series_file = series_file.map(Path::to_path_buf);
    store::init_store(&cfg).unwrap();
    let lib = Library::open(cfg).unwrap();
    let app = http::router(lib.clone(), None).merge(http::internal_router(lib.clone()));
    (tmp, lib, app)
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Body>,
    headers: &[(&str, &str)],
) -> (StatusCode, Vec<u8>, HeaderMap) {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-media-upstream-key", KEY);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let res = app
        .clone()
        .oneshot(b.body(body.unwrap_or_else(Body::empty)).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, bytes, headers)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let (s, b, _) = call(app, "GET", uri, None, &[]).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn get_json(app: &Router, uri: &str) -> Value {
    let (s, v) = get(app, uri).await;
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    v
}

async fn patch(app: &Router, id: &str, body: Value) -> (StatusCode, Value) {
    let (s, b, _) = call(
        app,
        "PATCH",
        &format!("/v1/media/items/{id}"),
        Some(Body::from(body.to_string())),
        &[("content-type", "application/json")],
    )
    .await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn png(w: u32, h: u32, shade: u8) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([shade, 100, 200]));
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// A file of the `Film` album, under the name the folder index gives it: `<title> (<year>) - <edition>`.
fn on_the_shelf(lib: &Library, dir: &Path, title: &str, shade: u8) -> String {
    let file = format!("film-{shade}.png");
    let src = dir.join(&file);
    std::fs::write(&src, png(8, 8, shade)).unwrap();
    let client = lucina_media::meta::ClientMeta {
        filename: Some(file),
        source: Some("folder".into()),
        album: Some("Film".into()),
        ..Default::default()
    };
    let r = ingest::ingest_file(lib, &src, None, &client, None).unwrap();
    lib.db
        .with(|c| {
            c.execute(
                "UPDATE items SET title = ?1 WHERE id = ?2",
                params![title, r.item_id],
            )
        })
        .unwrap();
    r.item_id
}

/// A file of the Gallery, with the name of a film: the album decides what is a film, not the name.
fn in_the_gallery(lib: &Library, dir: &Path, title: &str, shade: u8) -> String {
    let file = format!("phone-{shade}.png");
    let src = dir.join(&file);
    std::fs::write(&src, png(8, 8, shade)).unwrap();
    let client = lucina_media::meta::ClientMeta {
        filename: Some(file),
        source: Some("phone-ios".into()),
        album: Some("Camera".into()),
        ..Default::default()
    };
    let r = ingest::ingest_file(lib, &src, None, &client, None).unwrap();
    lib.db
        .with(|c| {
            c.execute(
                "UPDATE items SET title = ?1 WHERE id = ?2",
                params![title, r.item_id],
            )
        })
        .unwrap();
    r.item_id
}

/// The `film` object of a listed item, by its title.
fn films_by_title(list: &Value) -> Vec<(String, Value)> {
    list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["title"].as_str().unwrap().to_string(),
                i.get("film").cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
}

#[tokio::test]
async fn every_film_answer_carries_its_film_object() {
    let (tmp, lib, app) = setup(None);
    let dir = tmp.path();
    let chamber = on_the_shelf(
        &lib,
        dir,
        "Harry Potter and the Chamber of Secrets (2002) - Dansk dub + Dansk subs",
        11,
    );
    on_the_shelf(
        &lib,
        dir,
        "Harry Potter and the Prisoner of Azkaban - Dansk dub + Dansk subs",
        12,
    );
    on_the_shelf(&lib, dir, "Pokemon6 Jirachi - Dansk dub (AC3)", 13);
    on_the_shelf(
        &lib,
        dir,
        "Pokemon Jirachi Wish Maker (2003) - Dansk, Norsk, Svenska, Suomi dub + Dansk subs",
        14,
    );
    on_the_shelf(
        &lib,
        dir,
        "POKEMON dvd - Dansk dub + Whisper dansk subs",
        15,
    );
    on_the_shelf(&lib, dir, "Up (2009) - Dansk dub + Dansk subs", 16);
    on_the_shelf(
        &lib,
        dir,
        "Monster House (2006) - Dansk dub + Dansk subs",
        17,
    );
    on_the_shelf(&lib, dir, "G4 59373 - Dansk dub", 18);
    let photo = in_the_gallery(&lib, dir, "Up (2009) - Dansk dub + Dansk subs", 19);

    let (_, list) = get(&app, "/v1/media/items?scope=films").await;
    let got = films_by_title(&list);
    let of = |title: &str| -> Value {
        got.iter()
            .find(|(t, _)| t == title)
            .map(|(_, f)| f.clone())
            .unwrap_or_else(|| panic!("`{title}` is not in {got:?}"))
    };
    // The contract's own example, on the listing.
    assert_eq!(
        of("Harry Potter and the Chamber of Secrets (2002) - Dansk dub + Dansk subs"),
        json!({
            "key": "harry-potter-2",
            "name": "Harry Potter and the Chamber of Secrets",
            "year": 2002,
            "edition": "Dansk dub + Dansk subs",
            "series": { "id": "harry-potter", "name": "Harry Potter", "order": 2 },
        })
    );
    // The two files of one film share one key; a film of no series and a name nobody knows carry
    // their own.
    assert_eq!(
        of("Pokemon6 Jirachi - Dansk dub (AC3)")["key"],
        of("Pokemon Jirachi Wish Maker (2003) - Dansk, Norsk, Svenska, Suomi dub + Dansk subs")
            ["key"]
    );
    assert_eq!(
        of("POKEMON dvd - Dansk dub + Whisper dansk subs")["series"]["order"],
        Value::Null
    );
    assert_eq!(
        of("Up (2009) - Dansk dub + Dansk subs")["series"]["id"],
        "disney"
    );
    assert_eq!(
        of("Monster House (2006) - Dansk dub + Dansk subs")["series"],
        Value::Null
    );
    assert_eq!(
        of("G4 59373 - Dansk dub"),
        json!({
            "key": "g4-59373",
            "name": "G4 59373",
            "year": Value::Null,
            "edition": "Dansk dub",
            "series": Value::Null,
        })
    );
    // Every film of the listing carries one, so the app never has to ask twice.
    assert!(
        got.iter().all(|(_, f)| f.get("key").is_some()),
        "a scope=films answer without a film object: {got:?}"
    );

    // The same object on the item's own answer.
    let item = get_json(&app, &format!("/v1/media/items/{chamber}")).await;
    assert_eq!(
        item["film"],
        of("Harry Potter and the Chamber of Secrets (2002) - Dansk dub + Dansk subs")
    );
    assert_eq!(item["album"], "Film");

    // An item outside the films has none at all — not a null, nothing.
    for uri in [
        "/v1/media/items?scope=gallery",
        &format!("/v1/media/items/{photo}"),
    ] {
        let v = get_json(&app, uri).await;
        let items = v["items"]
            .as_array()
            .cloned()
            .unwrap_or_else(|| vec![v.clone()]);
        for i in items {
            assert_eq!(i["title"], "Up (2009) - Dansk dub + Dansk subs", "{uri}");
            assert!(
                i.get("film").is_none(),
                "a Gallery item answered with a film object: {i}"
            );
        }
    }
}

#[tokio::test]
async fn the_series_route_counts_the_films_it_has() {
    let (tmp, lib, app) = setup(None);
    let dir = tmp.path();
    on_the_shelf(
        &lib,
        dir,
        "Harry Potter and the Chamber of Secrets (2002) - Dansk dub",
        21,
    );
    on_the_shelf(
        &lib,
        dir,
        "Harry Potter and the Prisoner of Azkaban - Dansk dub",
        22,
    );
    on_the_shelf(&lib, dir, "Pokemon6 Jirachi - Dansk dub (AC3)", 23);
    on_the_shelf(
        &lib,
        dir,
        "Pokemon Jirachi Wish Maker (2003) - Dansk subs",
        24,
    );
    on_the_shelf(&lib, dir, "POKEMON dvd - Dansk dub", 25);
    on_the_shelf(&lib, dir, "Up (2009) - Dansk dub", 26);
    on_the_shelf(&lib, dir, "Monster House (2006) - Dansk dub", 27);
    on_the_shelf(&lib, dir, "G4 59373 - Dansk dub", 28);
    in_the_gallery(&lib, dir, "Toy Story (1995) - Dansk dub", 29);

    let want = json!([
        { "id": "pokemon", "name": "Pokémon", "films": 2, "items": 3 },
        { "id": "harry-potter", "name": "Harry Potter", "films": 2, "items": 2 },
        { "id": "disney", "name": "Disney", "films": 1, "items": 1 },
    ]);
    for uri in ["/v1/media/series?scope=films", "/v1/media/series"] {
        let v = get_json(&app, uri).await;
        assert_eq!(v["series"], want, "{uri}: in the order of the table, a film counted once, a Gallery file and a film of no series left out");
    }
    // A scope without series answers with none, and the same authentication as the item list.
    let (s, v) = get(&app, "/v1/media/series?scope=gallery").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({ "series": [] }));
    let (s, v) = get(&app, "/v1/media/series?scope=drive").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({ "series": [] }));
    let (s, _) = get(&app, "/v1/media/series?scope=everywhere").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Asked by hand: `call` always brings the right key along.
    for key in [Some("wrong"), None] {
        let mut b = Request::builder().uri("/v1/media/series");
        if let Some(k) = key {
            b = b.header("x-media-upstream-key", k);
        }
        let res = app
            .clone()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "the same key the item list needs, not {key:?}"
        );
    }
}

#[tokio::test]
async fn a_renamed_film_answers_with_the_new_film_object() {
    let (tmp, lib, app) = setup(None);
    let id = on_the_shelf(&lib, tmp.path(), "unknown-clip - Dansk dub", 31);
    let before = get_json(&app, &format!("/v1/media/items/{id}")).await;
    assert_eq!(
        before["film"],
        json!({ "key": "unknown-clip", "name": "unknown-clip", "year": Value::Null,
                "edition": "Dansk dub", "series": Value::Null })
    );
    let (s, after) = patch(
        &app,
        &id,
        json!({ "title": "Harry Potter and the Goblet of Fire (2005) - Dansk dub" }),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{after}");
    assert_eq!(
        after["film"]["key"], "harry-potter-4",
        "the title decides, so nothing is stored"
    );
    assert_eq!(after["film"]["series"]["name"], "Harry Potter");
    let again = get_json(&app, &format!("/v1/media/items/{id}")).await;
    assert_eq!(again["film"], after["film"]);
    let series = get_json(&app, "/v1/media/series?scope=films").await;
    assert_eq!(
        series["series"],
        json!([{ "id": "harry-potter", "name": "Harry Potter", "films": 1, "items": 1 }])
    );
}

#[tokio::test]
async fn the_owners_series_file_reaches_every_answer() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("series.toml");
    std::fs::write(
        &file,
        "[[series]]\nid = \"monster\"\nname = \"Monster House\"\n\n[[film]]\nmatch = \"Monster House (2006)\"\nname = \"Monster House\"\nyear = 2006\nseries = \"monster\"\n",
    )
    .unwrap();
    let (tmp, lib, app) = setup(Some(&file));
    let id = on_the_shelf(
        &lib,
        tmp.path(),
        "Monster House (2006) - Dansk dub + Dansk subs",
        41,
    );
    on_the_shelf(&lib, tmp.path(), "Up (2009) - Dansk dub", 42);
    let want = json!({
        "key": "monster-house-2006",
        "name": "Monster House",
        "year": 2006,
        "edition": "Dansk dub + Dansk subs",
        "series": { "id": "monster", "name": "Monster House", "order": Value::Null },
    });
    assert_eq!(
        films_by_title(&get_json(&app, "/v1/media/items?scope=films").await)
            .into_iter()
            .find(|(t, _)| t.starts_with("Monster House"))
            .unwrap()
            .1,
        want
    );
    assert_eq!(
        get_json(&app, &format!("/v1/media/items/{id}")).await["film"],
        want
    );
    assert_eq!(
        get_json(&app, "/v1/media/series?scope=films").await["series"],
        json!([
            { "id": "disney", "name": "Disney", "films": 1, "items": 1 },
            { "id": "monster", "name": "Monster House", "films": 1, "items": 1 },
        ]),
        "the table first, the file's own series after it"
    );

    // A broken file is the table alone, and the answers do not move.
    std::fs::write(
        &file,
        "[[film]]\nmatch = \"Monster House (2006)\"\nyear = \"this is not a year\"\n",
    )
    .unwrap();
    let table = get_json(&app, "/v1/media/items?scope=films").await;
    let monster = films_by_title(&table)
        .into_iter()
        .find(|(t, _)| t.starts_with("Monster House"))
        .unwrap()
        .1;
    assert_eq!(
        monster["series"],
        Value::Null,
        "the file cannot be read, so it decides nothing"
    );
    assert_eq!(
        get_json(&app, "/v1/media/series?scope=films").await["series"],
        json!([{ "id": "disney", "name": "Disney", "films": 1, "items": 1 }])
    );
}

/// Write a distinct fake Matroska file under `root/rel` so `index_folder` treats it as an in-place video.
fn write_episode(root: &Path, rel: &str, body: &[u8]) -> std::path::PathBuf {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, body).unwrap();
    p
}

#[tokio::test]
async fn episodes_and_shows_join_films_and_series_in_order() {
    let (tmp, lib, app) = setup(None);
    let film_dir = tmp.path().join("Film");
    let tv_dir = tmp.path().join("TV Series");
    let anime_dir = tmp.path().join("Anime");

    // Films in Film (including one in a subfolder with no episode number).
    write_episode(
        &film_dir,
        "Harry Potter/Harry Potter and the Chamber of Secrets (2002) - Dansk dub.mkv",
        b"hp2",
    );
    write_episode(&film_dir, "Up (2009) - Dansk dub.mkv", b"up2009");

    // Made-up show with two seasons and two files of one episode.
    write_episode(
        &tv_dir,
        "Test Show/Season 01/Test Show - S01E02.mkv",
        b"ts-s01e02-a",
    );
    write_episode(
        &tv_dir,
        "Test Show/Season 01/Test Show - S01E02 - Dansk dub.mkv",
        b"ts-s01e02-b",
    );
    write_episode(
        &tv_dir,
        "Test Show/Season 02/Test Show - S02E03.mkv",
        b"ts-s02e03",
    );

    // Show without season folders in Anime.
    write_episode(&anime_dir, "Flat Show/Flat Show - Ep 01.mkv", b"flat-1");
    write_episode(
        &anime_dir,
        "Flat Show/Flat Show - 02 (1080p).mkv",
        b"flat-2",
    );

    // A show whose name collides with a built-in film series must never join it.
    write_episode(
        &anime_dir,
        "Pokémon/Season 01/Pokémon - S01E02.mkv",
        b"pok-ep-2",
    );

    assert_eq!(
        ingest::index_folder(&lib, "Film", &film_dir).unwrap(),
        (2, 0)
    );
    assert_eq!(
        ingest::index_folder(&lib, "TV Series", &tv_dir).unwrap(),
        (3, 0)
    );
    assert_eq!(
        ingest::index_folder(&lib, "Anime", &anime_dir).unwrap(),
        (3, 0)
    );

    let list = get_json(&app, "/v1/media/items?scope=films").await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 8, "all films, TV series, and anime episodes");

    let item_by_title = |title: &str| -> &Value {
        items
            .iter()
            .find(|i| i["title"].as_str() == Some(title))
            .unwrap_or_else(|| panic!("`{title}` missing from {items:?}"))
    };

    // Season 1 episode: both `series` (Dec 23 shape) and `film` (episode in film object).
    let s1e2 = item_by_title("Test Show - S01E02");
    assert_eq!(
        s1e2["series"],
        json!({
            "show": "Test Show",
            "season": 1,
            "episode": 2,
            "folder": "Test Show/Season 01",
        })
    );
    assert_eq!(
        s1e2["film"],
        json!({
            "key": "test-show-s01e02",
            "name": "Episode 2",
            "year": Value::Null,
            "edition": Value::Null,
            "series": { "id": "test-show", "name": "Test Show", "order": 2 },
        })
    );

    // Second file of the same episode shares the key and carries its edition.
    let s1e2_dub = item_by_title("Test Show - S01E02 - Dansk dub");
    assert_eq!(s1e2_dub["film"]["key"], "test-show-s01e02");
    assert_eq!(s1e2_dub["film"]["edition"], "Dansk dub");
    assert_eq!(s1e2_dub["film"]["series"]["order"], 2);

    // Second season: "Season 2, episode 3" and order 203.
    let s2e3 = item_by_title("Test Show - S02E03");
    assert_eq!(
        s2e3["film"],
        json!({
            "key": "test-show-s02e03",
            "name": "Season 2, episode 3",
            "year": Value::Null,
            "edition": Value::Null,
            "series": { "id": "test-show", "name": "Test Show", "order": 203 },
        })
    );

    // Show without season folders: season 1, orders 1 and 2.
    let flat1 = item_by_title("Flat Show - Ep 01");
    assert_eq!(
        flat1["film"],
        json!({
            "key": "flat-show-s01e01",
            "name": "Episode 1",
            "year": Value::Null,
            "edition": Value::Null,
            "series": { "id": "flat-show", "name": "Flat Show", "order": 1 },
        })
    );
    let flat2 = item_by_title("Flat Show - 02 (1080p)");
    assert_eq!(
        flat2["film"],
        json!({
            "key": "flat-show-s01e02",
            "name": "Episode 2",
            "year": Value::Null,
            "edition": Value::Null,
            "series": { "id": "flat-show", "name": "Flat Show", "order": 2 },
        })
    );

    // Film in a subfolder never becomes an episode.
    let hp2 = item_by_title("Harry Potter and the Chamber of Secrets (2002) - Dansk dub");
    assert_eq!(hp2["film"]["key"], "harry-potter-2");
    assert_eq!(hp2["film"]["series"]["id"], "harry-potter");

    // Episode named Pokémon never joins the Pokémon film series.
    let pok_ep = item_by_title("Pokémon - S01E02");
    assert_ne!(pok_ep["film"]["series"]["id"], "pokemon");
    assert_eq!(pok_ep["film"]["series"]["name"], "Pokémon");
    assert_eq!(pok_ep["film"]["series"]["order"], 2);

    // Single-item endpoint returns the exact same `series` and `film`.
    let s1e2_id = s1e2["id"].as_str().unwrap();
    let single = get_json(&app, &format!("/v1/media/items/{s1e2_id}")).await;
    assert_eq!(single["series"], s1e2["series"]);
    assert_eq!(single["film"], s1e2["film"]);

    // GET /v1/media/series: film series first in table order, then shows sorted by name.
    let series = get_json(&app, "/v1/media/series?scope=films").await;
    assert_eq!(
        series["series"],
        json!([
            { "id": "harry-potter", "name": "Harry Potter", "films": 1, "items": 1 },
            { "id": "disney", "name": "Disney", "films": 1, "items": 1 },
            { "id": "flat-show", "name": "Flat Show", "films": 2, "items": 2 },
            { "id": "pokemon-show", "name": "Pokémon", "films": 1, "items": 1 },
            { "id": "test-show", "name": "Test Show", "films": 2, "items": 3 },
        ])
    );
}

#[tokio::test]
async fn the_owners_series_file_wins_over_episodes_and_films() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("series.toml");
    std::fs::write(
        &file,
        "[[series]]\nid = \"test-show\"\nname = \"The Owner's Show\"\n\n\
         [[film]]\nmatch = \"Test Show - S01E02\"\nname = \"Special Episode\"\n\n\
         [[film]]\nmatch = \"Up (2009)\"\nseries = \"test-show\"\norder = 99\n",
    )
    .unwrap();
    let (tmp, lib, app) = setup(Some(&file));
    let tv_dir = tmp.path().join("TV Series");
    let film_dir = tmp.path().join("Film");
    write_episode(
        &tv_dir,
        "Test Show/Season 01/Test Show - S01E02 - Dansk dub.mkv",
        b"ep2",
    );
    write_episode(&film_dir, "Up (2009) - Dansk dub.mkv", b"up");
    ingest::index_folder(&lib, "TV Series", &tv_dir).unwrap();
    ingest::index_folder(&lib, "Film", &film_dir).unwrap();

    let list = get_json(&app, "/v1/media/items?scope=films").await;
    let by_title = films_by_title(&list);
    let ep = by_title
        .iter()
        .find(|(t, _)| t == "Test Show - S01E02 - Dansk dub")
        .unwrap()
        .1
        .clone();
    assert_eq!(
        ep,
        json!({
            "key": "test-show-s01e02",
            "name": "Special Episode",
            "year": Value::Null,
            "edition": "Dansk dub",
            "series": { "id": "test-show", "name": "The Owner's Show", "order": 2 },
        })
    );
    let up = by_title
        .iter()
        .find(|(t, _)| t == "Up (2009) - Dansk dub")
        .unwrap()
        .1
        .clone();
    assert_eq!(up["key"], "test-show-99");
    assert_eq!(up["series"]["name"], "The Owner's Show");

    let series = get_json(&app, "/v1/media/series?scope=films").await;
    assert_eq!(
        series["series"],
        json!([
            { "id": "test-show", "name": "The Owner's Show", "films": 2, "items": 2 },
        ])
    );
}

#[tokio::test]
async fn hidden_folder_is_never_indexed_and_old_hidden_items_are_not_shown() {
    let (tmp, lib, app) = setup(None);
    let film_dir = tmp.path().join("Film");

    let real = write_episode(&film_dir, "Up (2009) - Dansk dub.mkv", b"real-up");
    let hidden_new = write_episode(
        &film_dir,
        ".rip-new/Harry Potter and the Chamber of Secrets (2002).mkv",
        b"rip-new",
    );
    let hidden_old_with_origin = write_episode(
        &film_dir,
        ".rip-old-origin/Toy Story (1995).mkv",
        b"rip-old-origin",
    );
    let hidden_old_no_origin = write_episode(
        &film_dir,
        ".rip-old-plain/Finding Nemo (2003).mkv",
        b"rip-old-plain",
    );

    // Simulate two items that were indexed from `.rip-…` before hidden folders were skipped:
    // one that already has `origin_folder`, and one that predates provenance tracking.
    let register_old = |p: &Path, title: &str, origin_folder: Option<&str>| {
        let ext_id = blake3::hash(p.to_string_lossy().as_bytes()).to_hex()[..32].to_string();
        ingest::register_external(
            &lib,
            "folder",
            &ext_id,
            &ingest::ExternalReq {
                kind: Some("video".into()),
                title: Some(title.into()),
                caption: None,
                created_at: None,
                duration_ms: None,
                mime: Some("video/x-matroska".into()),
                path: p.to_string_lossy().to_string(),
                links: Value::Null,
                album: Some("Film".into()),
                origin_root: Some("Film".into()),
                origin_folder: origin_folder.map(Into::into),
            },
        )
        .unwrap()
    };
    register_old(
        &hidden_old_with_origin,
        "Toy Story (1995)",
        Some(".rip-old-origin"),
    );
    register_old(&hidden_old_no_origin, "Finding Nemo (2003)", None);

    // Even before a rescan, the item with hidden `origin_folder` is already not shown.
    let before = get_json(&app, "/v1/media/items?scope=films").await;
    let before_titles: Vec<&str> = before["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert!(
        !before_titles.contains(&"Toy Story (1995)"),
        "hidden origin_folder must not be shown even before rescan: {before_titles:?}"
    );

    // Now run the indexer: hidden_new is never indexed, real is indexed, and old hidden items
    // are cleaned up without touching the files on disk.
    let (added, kept) = ingest::index_folder(&lib, "Film", &film_dir).unwrap();
    assert_eq!((added, kept), (1, 0));
    assert!(real.is_file());
    assert!(hidden_new.is_file());
    assert!(hidden_old_with_origin.is_file());
    assert!(hidden_old_no_origin.is_file());

    let after = get_json(&app, "/v1/media/items?scope=films").await;
    let after_titles: Vec<&str> = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap())
        .collect();
    assert_eq!(after_titles, vec!["Up (2009) - Dansk dub"]);

    let series = get_json(&app, "/v1/media/series?scope=films").await;
    assert_eq!(
        series["series"],
        json!([{ "id": "disney", "name": "Disney", "films": 1, "items": 1 }])
    );

    let albums = get_json(&app, "/v1/media/albums?scope=films").await;
    let film_album = albums["albums"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["title"] == "Film")
        .unwrap();
    assert_eq!(film_album["count"], 1);
}
