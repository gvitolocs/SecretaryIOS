use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context};
use tokio::process::Command;

use serde_json::Value;

use super::handlers::Extracted;
use super::timing::{Outcome, ShareTiming, Sizes};
use super::{clip, Part};
use crate::AppState;
// Moved to lucina-tools so web_extract shares them (Hermes web tools port).
pub(crate) use lucina_tools::tools::web::html_text;
pub(super) use lucina_tools::tools::web::public_ip;

/// Characters of text kept from one part (stored; the turn sees less).
pub(super) const MAX_TEXT: usize = 200_000;

pub(super) fn is_location(s: &str) -> bool {
    if s.starts_with("geo:") {
        return true;
    }
    reqwest::Url::parse(s).ok().is_some_and(|u| {
        let host = u.host_str().unwrap_or("");
        host == "maps.apple.com"
            || host == "maps.google.com"
            || host == "maps.app.goo.gl"
            || ((host == "google.com" || host.ends_with(".google.com"))
                && u.path().starts_with("/maps"))
    })
}
fn location(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("geo:") {
        return format!("Location: {}\n{s}", rest.replace(['?', '&'], " "));
    }
    let mut out = format!("Location: {s}");
    if let Ok(url) = reqwest::Url::parse(s) {
        for (k, v) in url.query_pairs() {
            if ["ll", "q", "query", "address", "name"].contains(&k.as_ref()) {
                out.push_str(&format!("\n{k}: {v}"));
            }
        }
    }
    out
}

pub(crate) async fn download(st: &AppState, input: &str) -> anyhow::Result<(Vec<u8>, String)> {
    // `st` only carries the test-only loopback override.
    #[cfg(not(debug_assertions))]
    let _ = st;
    tokio::time::timeout(Duration::from_secs(15), async {
        let mut url = reqwest::Url::parse(input)?;
        for redirects in 0..=5 {
            if !["http", "https"].contains(&url.scheme()) || !url.username().is_empty() || url.password().is_some() { bail!("unsupported URL"); }
            let host = url.host_str().context("URL has no host")?.trim_matches(['[', ']']).to_owned();
            let port = url.port_or_known_default().context("URL has no port")?;
            let addresses: Vec<SocketAddr> = match host.parse::<IpAddr>() { Ok(ip) => vec![SocketAddr::new(ip, port)], Err(_) => tokio::net::lookup_host((host.as_str(), port)).await?.collect() };
            if addresses.is_empty() { bail!("host has no addresses"); }
            for address in &addresses {
                let allowed = public_ip(address.ip());
                #[cfg(debug_assertions)]
                let allowed = allowed || (st.cfg.share.test_allow_loopback && address.ip().is_loopback());
                if !allowed { bail!("URL resolves to a forbidden address"); }
            }
            // Pin the checked DNS answer and disable environment proxies, so
            // resolution cannot change between validation and connection.
            let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).resolve_to_addrs(&host, &addresses).timeout(Duration::from_secs(15)).user_agent("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/130.0 Safari/537.36 LucinaShare/1").build()?;
            let mut response = http.get(url.clone()).send().await?;
            if response.status().is_redirection() {
                if redirects == 5 { bail!("too many redirects"); }
                let target = response.headers().get(reqwest::header::LOCATION).context("redirect missing location")?.to_str()?;
                url = url.join(target)?;
                continue;
            }
            response.error_for_status_ref()?;
            let mime = response.headers().get(reqwest::header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).unwrap_or("text/html").to_string();
            let mut data = Vec::new();
            while let Some(chunk) = response.chunk().await? { if data.len() + chunk.len() > 3 * 1024 * 1024 { bail!("page exceeds 3 MB"); } data.extend_from_slice(&chunk); }
            return Ok((data, mime));
        }
        bail!("too many redirects")
    }).await.context("page fetch timed out")?
}

/// Office/ODF text with structure: headings and slide titles on their own
/// lines. Up to `MAX_TEXT` characters.
pub(crate) fn document(path: &Path) -> anyhow::Result<String> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path)?)?;
    let mut names: Vec<String> = (0..archive.len().min(4096))
        .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_owned()))
        .filter(|name| {
            (name == "word/document.xml"
                || name.starts_with("word/header")
                || name.starts_with("word/footer")
                || name == "xl/sharedStrings.xml"
                || name.starts_with("ppt/slides/slide")
                || name == "content.xml")
                && name.ends_with(".xml")
        })
        .collect();
    // Slides in their order (slide2 before slide10).
    names.sort_by_key(|n| {
        let digits: String = n.chars().filter(char::is_ascii_digit).collect();
        let slides_first = if n.starts_with("ppt/slides/") { 0 } else { 1 };
        (slides_first, digits.parse::<u32>().unwrap_or(0))
    });
    let mut out = String::new();
    let mut budget = 16 * 1024 * 1024;
    for name in names {
        let file = archive.by_name(&name)?;
        let mut xml = String::new();
        let n = file.take(budget as u64).read_to_string(&mut xml)?;
        budget -= n;
        if let Some(slide) = name.strip_prefix("ppt/slides/slide") {
            out.push_str(&format!("\n## Slide {}\n", slide.trim_end_matches(".xml")));
        }
        out.push_str(&structured_xml_text(&xml));
        out.push('\n');
        if budget == 0 || out.len() > MAX_TEXT {
            break;
        }
    }
    if out.trim().is_empty() {
        bail!("document has no readable XML text (this format may be unsupported)");
    }
    Ok(clip(out.trim(), MAX_TEXT))
}

/// XML text where paragraphs (`w:p`, `a:p`, `text:p`, `text:h`) end lines
/// and headings (Word `w:pStyle` Heading/Title, ODF `text:h`) become `#` lines.
fn structured_xml_text(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        out.push_str(&unescape(&rest[..start]));
        let Some(end) = rest[start..].find('>') else {
            break;
        };
        let tag = &rest[start + 1..start + end];
        let closing = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap_or("");
        match (closing, name) {
            (true, "w:p" | "a:p" | "text:p" | "text:h" | "si") => out.push('\n'),
            (false, "w:pStyle")
                if ["Heading", "Title", "Titolo", "Overskrift"]
                    .iter()
                    .any(|h| tag.contains(h)) =>
            {
                out.push_str("# ")
            }
            (false, "text:h") if !tag.ends_with('/') => out.push_str("# "),
            (false, "w:tab" | "text:tab") => out.push('\t'),
            (false, "w:br" | "a:br" | "text:line-break") => out.push('\n'),
            _ => {}
        }
        rest = &rest[start + end + 1..];
    }
    out.lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty() && l != "#")
        .collect::<Vec<_>>()
        .join("\n")
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

pub(super) async fn command(bin: &str, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new(bin)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await?;
    if !output.status.success() {
        bail!(
            "{bin}: {}",
            clip(&String::from_utf8_lossy(&output.stderr), 400)
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}
pub(crate) async fn ocr(path: &Path) -> anyhow::Result<String> {
    let langs = command("tesseract", &["--list-langs"])
        .await
        .unwrap_or_default();
    let mut selected = vec!["eng"];
    for lang in ["ita", "dan"] {
        if langs.lines().any(|s| s.trim() == lang) {
            selected.push(lang);
        }
    }
    command(
        "tesseract",
        &[
            path.to_str().context("invalid image path")?,
            "stdout",
            "-l",
            &selected.join("+"),
        ],
    )
    .await
}
/// Below this, tesseract's orientation guess is noise (real pages score about 10).
const MIN_ORIENTATION_CONFIDENCE: f64 = 3.0;

/// The clockwise turn that puts text upright, from `tesseract --psm 0`.
fn osd_rotation(out: &str) -> Option<u32> {
    let field = |name: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(name)?.trim().parse::<f64>().ok())
    };
    let rotate = field("Rotate:")? as u32;
    (matches!(rotate, 90 | 180 | 270)
        && field("Orientation confidence:")? >= MIN_ORIENTATION_CONFIDENCE)
        .then_some(rotate)
}

/// A photo of a screen or a page taken any way up: text the wrong way round defeats OCR, and vision then swaps
/// labels and misses values (a crash screen photographed upside down, 3 Nov 2026). No text: nothing changes.
async fn turn_upright(jpg: &Path) {
    let Some(path) = jpg.to_str() else { return };
    let Ok(out) = command("tesseract", &[path, "stdout", "--psm", "0"]).await else {
        return;
    };
    if let Some(rotate) = osd_rotation(&out) {
        tracing::info!(rotate, "turning a picture upright before reading it");
        if let Err(e) = command(
            "convert",
            &[path, "-rotate", &rotate.to_string(), "-quality", "90", path],
        )
        .await
        {
            tracing::warn!(error = %e, "could not turn the picture");
        }
    }
}

/// Words needed before a picture counts as having text to read closely.
const CLOSE_READ_MIN_WORDS: usize = 8;
/// Text filling more of the picture than this gains nothing from a crop.
const CLOSE_READ_MAX_AREA: f64 = 0.7;

/// Where the text is, from `tesseract tsv`, with a margin: `(x, y, w, h)` in pixels. `None`: too little text, or
/// it already fills the picture.
fn text_box(tsv: &str) -> Option<(i64, i64, i64, i64)> {
    let (mut page_w, mut page_h) = (0, 0);
    let (mut x0, mut y0, mut x1, mut y1) = (i64::MAX, i64::MAX, 0, 0);
    let mut words = 0;
    for l in tsv.lines().skip(1) {
        let c: Vec<&str> = l.split('\t').collect();
        let [level, _, _, _, _, _, left, top, width, height, conf, text] = c[..] else {
            continue;
        };
        let n = |v: &str| v.parse::<i64>().unwrap_or(0);
        if level == "1" {
            (page_w, page_h) = (n(width), n(height));
        } else if level == "5"
            && conf.parse::<f64>().unwrap_or(0.0) >= 20.0
            && text.trim().chars().count() >= 3
        {
            words += 1;
            x0 = x0.min(n(left));
            y0 = y0.min(n(top));
            x1 = x1.max(n(left) + n(width));
            y1 = y1.max(n(top) + n(height));
        }
    }
    if words < CLOSE_READ_MIN_WORDS || page_w == 0 || page_h == 0 {
        return None;
    }
    let (mx, my) = (page_w * 4 / 100, page_h * 4 / 100);
    let (x, y) = ((x0 - mx).max(0), (y0 - my).max(0));
    let (w, h) = ((x1 + mx).min(page_w) - x, (y1 + my).min(page_h) - y);
    (((w * h) as f64) < CLOSE_READ_MAX_AREA * (page_w * page_h) as f64).then_some((x, y, w, h))
}

/// A second look at just the text area, enlarged: a photo of a screen gives the model far more pixels per digit.
/// With the text it found goes the outcome of the look: `skipped` when the letters cover too much of the
/// page to be worth enlarging, `error` when one of its commands or the model itself failed.
async fn close_reading(
    st: &AppState,
    jpg: &Path,
    timing: &ShareTiming,
    route: super::vision::Route,
) -> (Option<String>, Outcome, Option<String>) {
    // The whole of this reading holds a vision use. The server it checks here is the one it reads from
    // below, and a lease release must not step between the two looks: it waits for this guard instead.
    let _use = super::vision::hold_use(st);
    let Some(path) = jpg.to_str() else {
        return (None, Outcome::Error, None);
    };
    // The second look reads with the server that just answered; it never starts one of its own. Gone
    // already (an idle stop, a lease given back for the text model) is worth a word to the owner, not
    // only a log line: without it the share silently loses its careful read of the small print.
    if route.endpoint(st).is_none() && super::vision::running(st).await.is_none() {
        return (
            None,
            Outcome::Error,
            Some("the close reading did not run: the vision server was gone".into()),
        );
    }
    let Ok(tsv) = command("tesseract", &[path, "stdout", "-l", "eng", "tsv"]).await else {
        return (None, Outcome::Error, None);
    };
    let Some((x, y, w, h)) = text_box(&tsv) else {
        return (None, Outcome::Skipped, None);
    };
    let crop = jpg.with_extension("close.jpg");
    let geometry = format!("{w}x{h}+{x}+{y}");
    let Some(out) = crop.to_str() else {
        return (None, Outcome::Error, None);
    };
    let args = [
        path,
        "-crop",
        &geometry,
        "+repage",
        "-resize",
        "1536x1536",
        "-quality",
        "92",
        out,
    ];
    if command("convert", &args).await.is_err() {
        return (None, Outcome::Error, None);
    }
    let read = super::vision::read_text(st, &crop, timing, route).await;
    let _ = tokio::fs::remove_file(&crop).await;
    match read {
        Ok(s) => (Some(s), Outcome::Ok, None),
        Err(e) => {
            tracing::warn!(error = %e, "the close reading failed");
            (None, Outcome::Error, None)
        }
    }
}

/// Hand the GPU lease back to the text model before asking it. The release logs its own single warning
/// when it cannot confirm the server stopped; here that is never fatal, the read simply goes on.
pub(super) async fn lease_back(st: &AppState) {
    let _ = super::vision::release_for_text(st).await;
}

/// [`lease_back`] for the route that read the picture. A notebook's next ask is this machine's own, not the
/// share's turn, so its lease is given back to the reader that took it: on the default deployment the turn runs
/// on the free chain, `release_for_text` returns at its gate, and a lease taken by a notebook's page was never
/// given back at all (TC-C038, round 7, finding 3).
async fn lease_back_for_route(st: &AppState, route: super::vision::Route) {
    if route.fails_without_it() {
        let _ = super::vision::release_for_reader(st).await;
    } else {
        lease_back(st).await;
    }
}

/// The reading, folded: whoever read the picture, the text the share stores and the agent sees has this
/// one shape.
fn fold(x: &mut Extracted, description: &str, close: Option<String>, text: &str) {
    x.text = match close {
        Some(c) => {
            format!("Vision: {description}\nClose reading of the text:\n{c}\nOCR text:\n{text}")
        }
        None => format!("Vision: {description}\nOCR text:\n{text}"),
    };
}

/// The close reading (only when vision answered) folded into the extracted text. A close reading that
/// could not run for want of a server is reported in `x.warnings`, not only in the log.
async fn image_close(
    st: &AppState,
    x: &mut Extracted,
    description: &str,
    text: &str,
    jpg: &Path,
    timing: &ShareTiming,
    route: super::vision::Route,
) {
    let close = if description.is_empty() {
        None
    } else {
        let close_phase = timing.begin("close_reading", false);
        let (read, outcome, warning) = close_reading(st, jpg, timing, route).await;
        close_phase.finish(
            outcome,
            Sizes::chars(read.as_ref().map_or(0, |s| s.chars().count())),
        );
        if let Some(w) = warning {
            x.warnings.push(w);
        }
        read
    };
    fold(x, description, close, text);
}

/// This much OCR text (a screenshot, a page) is worth answering from at once when the GPU is taken.
pub(super) const ENOUGH_OCR_CHARS: usize = 80;
/// A ≤1536 px JPEG copy for vision and OCR. The copy carries no metadata of the original: no profile,
/// no EXIF — what the cloud reader may receive is the picture, nothing beside it.
async fn vision_jpeg(path: &Path) -> anyhow::Result<std::path::PathBuf> {
    let jpg = path.with_extension("vision.jpg");
    let input = path.to_str().context("invalid image path")?;
    let output = jpg.to_str().context("invalid image path")?;
    if command(
        "convert",
        &[
            &format!("{input}[0]"),
            "-auto-orient",
            "-thumbnail",
            "1536x1536>",
            "-background",
            "white",
            "-alpha",
            "remove",
            "+profile",
            "*",
            "-quality",
            "85",
            output,
        ],
    )
    .await
    .is_err()
    {
        command(
            "ffmpeg",
            &[
                "-nostdin",
                "-y",
                "-i",
                input,
                "-vf",
                "scale=w='min(1536,iw)':h='min(1536,ih)':force_original_aspect_ratio=decrease",
                "-frames:v",
                "1",
                "-map_metadata",
                "-1",
                output,
            ],
        )
        .await?;
    }
    Ok(jpg)
}
/// Vision description (with the model's category) plus OCR text, offered to the picture reader the
/// choice names first and to this machine's model otherwise.
///
/// `text_model` is the model this read may ask for the fields it extracts, and the caller names it: a share
/// asks the model her turns run on, a notebook asks the model its own route has (`notebooks.rs`, TC-C038
/// finding 1). `route` is the same argument for the picture itself, and it is not the same answer: the
/// owner's picture endpoint is written for shares, so a notebook's look stays on this machine and fails
/// there rather than leaving it (TC-C038, finding 2).
///
/// `source`, when this machine has the owner's own copy, is where it stands: the secret keeper's trees are
/// asked of that, not of a work copy. `note`, `name` and `from_owner_share` are the owner's words beside
/// this share, its name, and whether the owner handed the picture over in the turn being answered — the
/// inputs that decide whether the free Qoder model reads it in one call or this machine's model does
/// (`vision::read_picture`).
#[allow(clippy::too_many_arguments)]
async fn image(
    st: &AppState,
    path: &Path,
    source: Option<&Path>,
    note: &str,
    name: &str,
    from_owner_share: bool,
    timing: &ShareTiming,
    text_model: &dyn lucina_llm::ChatModel,
    route: super::vision::Route,
) -> anyhow::Result<Extracted> {
    let source = source.unwrap_or(path);
    // TC-C068 §4: for a picture that cannot leave this machine, decided before a word of it is read, the
    // local model starts while the file is prepared — the card and the cold load run beside the thumbnail,
    // the turning and the text recognition instead of in front of them. The reader's choice is
    // `choose_reader`'s and is not duplicated here, and a picture the picture itself still decides starts
    // nothing. It is stopped if this read ends before it reached the model.
    let warming = super::vision::Warming::ask(st, route, from_owner_share, timing);
    let thumbnail = timing.begin("thumbnail", true);
    let jpg = vision_jpeg(path).await;
    let made = Outcome::of(&jpg);
    thumbnail.finish(made, Sizes::NONE);
    let jpg = jpg?;
    let upright = timing.begin("upright", false);
    turn_upright(&jpg).await;
    upright.finish(Outcome::Ok, Sizes::NONE);
    let mut x = Extracted::new("image");
    // OCR first, it takes seconds: a busy GPU (a cold vision start, the lease) must not cost the
    // text. Vision has its own budget inside the read's limit, so a slow one only loses itself.
    let ocr_phase = timing.begin("ocr", true);
    let (text, ocr_ok) = match ocr(&jpg).await {
        Ok(s) => {
            let text = s.trim().to_owned();
            ocr_phase.finish(Outcome::Ok, Sizes::chars(text.chars().count()));
            (text, true)
        }
        Err(e) => {
            ocr_phase.finish(Outcome::Error, Sizes::NONE);
            x.warnings.push(format!("OCR failed: {e}"));
            (String::new(), false)
        }
    };
    if route.fails_without_it() {
        // A notebook's picture is this machine's model and no other. It never reaches the free Qoder reader
        // (that one reads a picture the owner handed over in the turn), and it never sends the page to the
        // owner's share endpoint: it looks here, under the GPU lease, the description and the close reading
        // held in one use. A look that cannot answer fails the read with the sentence the notebook's text
        // route says (TC-C038, finding 2), rather than going on from the OCR words the way a share does.
        let vision_use = super::vision::hold_use(st);
        let vision = timing.begin("vision", true);
        let description = match tokio::time::timeout(
            st.cfg.share.vision_budget,
            super::vision::describe(
                st,
                &jpg,
                text.chars().count() < ENOUGH_OCR_CHARS,
                timing,
                route,
            ),
        )
        .await
        {
            Ok(Ok(s)) => {
                let chars = s.chars().count();
                let (category, description) = super::vision::split_category(&s);
                x.subtype = category;
                vision.finish(Outcome::Ok, Sizes::chars(chars));
                description
            }
            Ok(Err(e)) => {
                vision.finish(Outcome::Error, Sizes::NONE);
                tracing::warn!(error = %e, "notebooks: this machine did not read the picture");
                return Err(lucina_llm::LlmError::NoLocalModel.into());
            }
            Err(_) => {
                vision.finish(Outcome::Timeout, Sizes::NONE);
                tracing::warn!(
                    seconds = st.cfg.share.vision_budget.as_secs(),
                    "notebooks: this machine did not read the picture in time"
                );
                return Err(lucina_llm::LlmError::NoLocalModel.into());
            }
        };
        // Only when vision answered: the server is up, so this costs seconds.
        image_close(st, &mut x, &description, &text, &jpg, timing, route).await;
        drop(vision_use);
    } else {
        // One decision, made before any reader starts (see `vision::read_picture`): only a picture the owner
        // handed over, that nothing marks private and whose text could be read, is Qoder's to read in one call.
        let picture = super::vision::read_picture(
            st,
            &jpg,
            source,
            note,
            name,
            &text,
            from_owner_share,
            ocr_ok,
            timing,
        )
        .await;
        x.reader = Some(picture.reader.label().to_owned());
        x.subtype = picture.category;
        if let Some(w) = picture.warning {
            x.warnings.push(w);
        }
        match picture.reader {
            // Both questions were answered by the one call: no second look, no server, no lease.
            super::vision::Reader::Qoder => {
                fold(&mut x, &picture.description, picture.close, &text)
            }
            // The local reader's careful look is the second half of its use, so it runs before that ends.
            super::vision::Reader::Local => {
                image_close(st, &mut x, &picture.description, &text, &jpg, timing, route).await;
            }
        }
        drop(picture.vision_use);
    }
    // The lease the vision server holds goes back only right before the text model is asked (it is local,
    // and 503s while the GPU is busy): the next picture of the share finds the server up, not cold.
    match x.subtype.as_deref() {
        Some("receipt") => {
            lease_back_for_route(st, route).await;
            let phase = timing.begin("structured", false);
            let fields = super::structured::receipt(text_model, &x.text).await;
            phase.finish(
                Outcome::of(&fields),
                Sizes::chars(
                    fields
                        .as_ref()
                        .ok()
                        .map_or(0, |v| v.to_string().chars().count()),
                ),
            );
            x.structured = fields.unwrap_or(Value::Null);
        }
        Some("document_photo") if super::structured::looks_like_invoice(&text) => {
            lease_back_for_route(st, route).await;
            let phase = timing.begin("structured", false);
            let fields = super::structured::invoice(text_model, &text).await;
            phase.finish(
                Outcome::of(&fields),
                Sizes::chars(
                    fields
                        .as_ref()
                        .ok()
                        .map_or(0, |v| v.to_string().chars().count()),
                ),
            );
            x.structured = fields.unwrap_or(Value::Null);
            if !x.structured.is_null() {
                x.subtype = Some("invoice".into());
            }
        }
        Some("screenshot_error") => {
            x.structured = serde_json::json!({ "error": clip(text.trim(), 2000) });
        }
        _ => {}
    }
    // The read is over: a start that is still coming up was not needed after all, and it is stopped here
    // rather than left holding the card (`Server`'s own drop does the signalling).
    drop(warming);
    Ok(x)
}
/// The words of a PDF: its text layer, plus a page read of the first page when the file is a scan. The model
/// that turns those words into invoice fields is the caller's, and so is the route its pages are looked at
/// through — for the same reason: [`image`]. `note`, `name` and `from_owner_share` ride to that first-page
/// read, so a scanned page is offered the same reader the share's own pictures are (`vision::read_picture`).
pub(crate) async fn pdf(
    st: &AppState,
    path: &Path,
    note: &str,
    from_owner_share: bool,
    text_model: &dyn lucina_llm::ChatModel,
    route: super::vision::Route,
) -> anyhow::Result<Extracted> {
    // A read of this machine's that ends by being given up on, rather than by an exit below, still holds the
    // lease it took: the guard claims it back when the future goes away (TC-C038, round 7, finding 2).
    let mut lease = super::vision::ReadLease::arm(st, route);
    let path_owned = path.to_owned();
    let (text, pages, images) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let doc = lopdf::Document::load(&path_owned)?;
        let pages = doc.get_pages();
        let text = pdf_extract::extract_text(&path_owned).unwrap_or_default();
        let mut images = Vec::new();
        if text.trim().chars().count() < 200 {
            for (_, id) in pages.iter().take(5) {
                // Resources can be inherited from the page tree.
                let (resource, ancestors) = doc.get_page_resources(*id)?;
                let resources = resource.into_iter().chain(
                    ancestors
                        .iter()
                        .filter_map(|id| doc.get_dictionary(*id).ok()),
                );
                for resources in resources {
                    let Ok(xobjects) = resources.get(b"XObject").and_then(|o| {
                        o.as_dict()
                            .or_else(|_| o.as_reference().and_then(|id| doc.get_dictionary(id)))
                    }) else {
                        continue;
                    };
                    for (_, object) in xobjects.iter() {
                        let Ok(stream) = object
                            .as_reference()
                            .and_then(|id| doc.get_object(id))
                            .and_then(|o| o.as_stream())
                        else {
                            continue;
                        };
                        if stream.dict.get(b"Subtype").and_then(|o| o.as_name()).ok()
                            != Some(b"Image")
                        {
                            continue;
                        }
                        let dct = stream.dict.get(b"Filter").ok().is_some_and(|f| {
                            f.as_name().is_ok_and(|n| n == b"DCTDecode")
                                || f.as_array().is_ok_and(|a| {
                                    a.iter()
                                        .any(|o| o.as_name().is_ok_and(|n| n == b"DCTDecode"))
                                })
                        });
                        if dct && stream.content.len() <= 20 * 1024 * 1024 {
                            images.push(stream.content.clone());
                            break;
                        }
                    }
                    if images.len() >= 5 {
                        break;
                    }
                }
            }
        }
        Ok((clip(&text, MAX_TEXT), pages.len(), images))
    })
    .await??;
    let mut x = Extracted::new("pdf");
    x.text = format!("PDF, {pages} pages\n{}", text.trim());
    x.title = text
        .lines()
        .map(str::trim)
        .find(|l| l.chars().count() >= 3)
        .map(|l| clip(l, 120));
    if !images.is_empty() {
        x.warnings.push("scanned PDF: text read with OCR".into());
    }
    for (i, bytes) in images.iter().take(5).enumerate() {
        let img = path.with_extension(format!("page-{i}.jpg"));
        tokio::fs::write(&img, bytes).await?;
        let page = if i == 0 {
            // The page read of a PDF is not an image share: it writes no timing lines of its own,
            // the read of the whole file does. The owner's words and where the file came from ride
            // along with the page, and the reader that read it is the file's reader. A share goes on with
            // the words it has and says what it lost; a notebook has no other picture model, and its read
            // stops where this machine's did (TC-C038, finding 2) — stopping holding the card with it,
            // since the release below is the share's own way out and a notebook returns before it gets
            // there (round 6, finding 2).
            match image(
                st,
                &img,
                Some(path),
                note,
                &path.file_name().unwrap_or_default().to_string_lossy(),
                from_owner_share,
                ShareTiming::silent(),
                text_model,
                route,
            )
            .await
            {
                Ok(p) => {
                    x.reader = p.reader;
                    Ok(p.text)
                }
                Err(e) => {
                    if route.fails_without_it() {
                        lease.release().await;
                        return Err(e);
                    }
                    Err(e)
                }
            }
        } else {
            ocr(&img).await
        };
        x.text.push_str(&format!(
            "\n## Page {} (scanned)\n{}",
            i + 1,
            page.unwrap_or_else(|e| format!("could not be read: {e}"))
        ));
    }
    if super::structured::looks_like_invoice(&x.text) {
        // The page reads above release on their own way out, but a failed one returns before it does, so
        // the lease is given back here too: the fields come from the text model of the read's own route.
        if route.fails_without_it() {
            lease.release().await;
        } else {
            lease_back(st).await;
        }
        let fields = super::structured::invoice(text_model, &x.text)
            .await
            .unwrap_or(Value::Null);
        if !fields.is_null() {
            x.subtype = Some("invoice".into());
            x.structured = fields;
        }
    }
    // A read that worked is the way out nothing released: a scanned passport is neither a receipt nor an
    // invoice, so the server this machine leased stayed in the slot until the idle timer took it — its idle
    // clock reset by the look's own last call — and the notebook's next ask went to this same card, which the
    // holder had just taken the room out of (TC-C038, round 7, finding 2). Idle for a share, whose release is
    // timed to the text ask above.
    lease.release().await;
    Ok(x)
}
/// The recording of a voice note is silent: its peak is under -60 dBFS, or no 20 ms frame is above the noise gate
/// (docs/share.md "Quiet voice notes"). There is nothing to transcribe, so Whisper is not asked.
#[derive(Debug)]
pub(super) struct Silent;
impl std::fmt::Display for Silent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the recording was silent")
    }
}
impl std::error::Error for Silent {}

/// Measure the 16 kHz WAV of a voice note and lift quiet speech in place (the speech-to-text copy only: this is the work file, the
/// stored original is untouched). `Err(Silent)` for a silent recording. The same rules as the voice socket
/// (`crate::voice_rules`, Verus-checked). Numbers only in the log, never audio or text.
async fn level_wav(wav: &Path) -> anyhow::Result<()> {
    let bytes = tokio::fs::read(wav).await?;
    let outcome = tokio::task::spawn_blocking(move || {
        let (samples, rate) = crate::voice_level::wav_samples(&bytes)?;
        if rate != 16_000 {
            return None;
        }
        let analysis = crate::voice_level::analyse(&samples);
        let lifted = analysis
            .normalised(&samples)
            .map(|v| crate::voice_level::wav_of(&v, rate));
        Some((analysis.level, lifted))
    })
    .await?;
    let Some((level, lifted)) = outcome else {
        return Ok(());
    };
    log_level(&level, false);
    if level.silent {
        return Err(Silent.into());
    }
    if let Some(wav_bytes) = lifted {
        tokio::fs::write(wav, wav_bytes).await?;
    }
    Ok(())
}

/// The `share_level` log line: numbers only, never audio or text. `on_device`: the note came with the phone's own transcript, so
/// this is a record only and changed nothing.
fn log_level(level: &crate::voice_level::Level, on_device: bool) {
    let (peak, rms, speech, gain) = level.rounded();
    tracing::info!(target: "lucina_server::share", event = "share_level", in_peak_dbfs = peak, in_rms_dbfs = rms,
        speech_rms_dbfs = speech, gain_db = gain, silent = level.silent, on_device, "voice note level");
}

/// A voice note with an on-device transcript skips Whisper, and with it the level check. Measure it anyway, for the record only,
/// off the critical path: the reply never waits for it and never changes because of it (the transcript proves there was speech).
/// The file is hard-linked first, so the share's clean-up cannot take it away from the task; no link, no measurement.
fn record_level_in_background(path: &Path) {
    let link = path.with_extension("level.src");
    let _ = std::fs::remove_file(&link);
    if std::fs::hard_link(path, &link).is_err() {
        return;
    }
    tokio::spawn(async move {
        let decoded = tokio::time::timeout(
            std::time::Duration::from_secs(120),
            Command::new("ffmpeg")
                .args(["-nostdin", "-loglevel", "error", "-i"])
                .arg(&link)
                .args([
                    "-t", "600", "-vn", "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1",
                ])
                .kill_on_drop(true)
                .output(),
        )
        .await;
        let _ = tokio::fs::remove_file(&link).await;
        let Ok(Ok(out)) = decoded else { return };
        if !out.status.success() {
            return;
        }
        let level = tokio::task::spawn_blocking(move || {
            crate::voice_level::analyse(&crate::voice_level::samples_of(&out.stdout)).level
        })
        .await;
        if let Ok(level) = level {
            log_level(&level, true);
        }
    });
}

/// 16 kHz mono WAV of the first ten minutes for voice notes, otherwise 30, then Whisper. A voice note is measured first: silent ->
/// `Err(Silent)`, quiet -> lifted towards -20 dBFS before Whisper.
pub(super) async fn transcribe(
    st: &AppState,
    path: &Path,
    voice: bool,
) -> anyhow::Result<(String, f64)> {
    let wav = path.with_extension("share.wav");
    command(
        "ffmpeg",
        &[
            "-nostdin",
            "-y",
            "-i",
            path.to_str().context("invalid path")?,
            "-t",
            if voice { "600" } else { "1800" },
            "-vn",
            "-ac",
            "1",
            "-ar",
            "16000",
            "-c:a",
            "pcm_s16le",
            wav.to_str().context("invalid path")?,
        ],
    )
    .await?;
    if voice {
        level_wav(&wav).await?;
    }
    // Whisper needs the card the vision server may still hold.
    lease_back(st).await;
    let share = &st.cfg.share;
    let duration = lucina_memo::transcribe::duration(&share.whisper, &wav).await?;
    // A short clip (a voice note, chat voice) takes the small, quick Whisper when one is set up: it must not
    // wait out the long GPU lease the big model needs while Qwen holds the card.
    let cfg = match &share.whisper_short {
        Some(short) if duration <= share.whisper_short_secs => short,
        _ => &share.whisper,
    };
    let work = path.with_extension("whisper-work");
    tokio::fs::create_dir_all(&work).await?;
    let started = std::time::Instant::now();
    let transcript =
        lucina_memo::transcribe::transcribe(cfg, &wav, &work, duration, cfg.gpu_wait).await?;
    tracing::info!(target: "lucina_server::share", event = "share_stt", short = !std::ptr::eq(cfg, &share.whisper),
        clip_s = duration, ms = started.elapsed().as_millis() as u64, chars = transcript.text().chars().count(), "share transcribed");
    Ok((transcript.text(), duration))
}
async fn audio(
    st: &AppState,
    path: &Path,
    on_device: Option<&str>,
    voice: bool,
) -> anyhow::Result<Extracted> {
    let mut x = Extracted::new("audio");
    let mut silent = false;
    let (transcript, source) = match on_device.filter(|t| !t.trim().is_empty()) {
        // The phone's own transcript gets the Voice Learn vocabulary like Whisper's does (lucina-memo).
        Some(t) => {
            if voice {
                record_level_in_background(path);
            }
            (
                Box::pin(crate::voice_learn::correct_transcript(st, t.trim())).await,
                "on-device",
            )
        }
        None => match transcribe(st, path, voice).await {
            Ok((t, _)) => (t, "whisper"),
            Err(e) => {
                silent = e.downcast_ref::<Silent>().is_some();
                x.warnings.push(format!("transcription failed: {e}"));
                (String::new(), "none")
            }
        },
    };
    let duration = lucina_memo::transcribe::duration(&st.cfg.share.whisper, path)
        .await
        .ok();
    x.structured = serde_json::json!({ "duration_s": duration, "transcript_source": source });
    if silent {
        // The share reply says so ("The recording was silent: check the microphone."), not "I couldn't hear you".
        x.structured["silent"] = serde_json::json!(true);
    }
    if voice {
        x.subtype = Some("voice".into());
        x.text = transcript.trim().to_owned();
    } else {
        x.text = format!("Transcript ({source}):\n{transcript}");
    }
    Ok(x)
}
/// Up to six key frames: scene changes, else evenly spaced.
async fn key_frames(path: &Path, duration: f64) -> Vec<std::path::PathBuf> {
    let Some(input) = path.to_str() else {
        return Vec::new();
    };
    let pattern = path.with_extension("scene-%02d.jpg");
    let _ = command(
        "ffmpeg",
        &[
            "-nostdin",
            "-y",
            "-i",
            input,
            "-vf",
            "select='gt(scene,0.4)',scale='min(1280,iw)':-2",
            "-vsync",
            "vfr",
            "-frames:v",
            "6",
            pattern.to_str().unwrap_or_default(),
        ],
    )
    .await;
    let mut frames: Vec<_> = (1..=6)
        .map(|i| path.with_extension(format!("scene-{i:02}.jpg")))
        .filter(|p| p.exists())
        .collect();
    if frames.len() < 3 {
        frames.clear();
        for (i, at) in [0.1, 0.3, 0.5, 0.7, 0.9].iter().enumerate() {
            let out = path.with_extension(format!("even-{i}.jpg"));
            let ok = command(
                "ffmpeg",
                &[
                    "-nostdin",
                    "-y",
                    "-ss",
                    &format!("{:.2}", duration * at),
                    "-i",
                    input,
                    "-frames:v",
                    "1",
                    "-vf",
                    "scale='min(1280,iw)':-2",
                    out.to_str().unwrap_or_default(),
                ],
            )
            .await
            .is_ok();
            if ok && out.exists() {
                frames.push(out);
            }
        }
    }
    frames
}
async fn video(
    st: &AppState,
    path: &Path,
    on_device: Option<&str>,
    timing: &ShareTiming,
) -> anyhow::Result<Extracted> {
    let mut x = audio(st, path, on_device, false).await?;
    x.kind = "video";
    let duration = x.structured["duration_s"].as_f64().unwrap_or(0.0);
    let frames = key_frames(path, duration).await;
    if frames.is_empty() {
        x.warnings
            .push("no frames could be taken from the video".into());
    }
    // One line for the whole look at the frames: six of them would be a line each,
    // and what matters here is that the frames were what the video spent its time on.
    let phase = timing.begin("frames", true);
    let mut chars = 0;
    // A frame belongs to the video's own line, not to one of its own: the shared collector of no share
    // costs nothing per frame.
    let silent = ShareTiming::silent();
    for (i, frame) in frames.iter().enumerate() {
        let described =
            match super::vision::describe(st, frame, true, silent, super::vision::Route::Share)
                .await
            {
                Ok(s) => {
                    chars += s.chars().count();
                    super::vision::split_category(&s).1
                }
                Err(e) => format!("could not be read: {e}"),
            };
        x.text
            .push_str(&format!("\n## Frame {}\n{described}", i + 1));
    }
    // The frames are the last thing the video asked the GPU for: give the lease back before whatever
    // reads the text model next (the summary of all this text, the turn itself).
    lease_back(st).await;
    phase.finish(
        if frames.is_empty() {
            Outcome::Skipped
        } else {
            Outcome::Ok
        },
        Sizes::chars(chars),
    );
    x.structured["frames"] = serde_json::json!(frames.len());
    Ok(x)
}
/// YouTube: the watch page's title, channel, description and captions.
async fn youtube(st: &AppState, url: &str, lang: &str) -> anyhow::Result<Extracted> {
    use super::handlers::youtube as yt;
    let (page, _) = download(st, url).await?;
    let page = String::from_utf8_lossy(&page);
    let (title, channel, description) = yt::page_meta(&page);
    let tracks = yt::caption_tracks(&page);
    let transcript = match yt::pick_track(&tracks, lang) {
        Some(track) => match download(st, &yt::timedtext_url(track)).await {
            Ok((body, _)) => Some(yt::parse_timedtext(&String::from_utf8_lossy(&body)))
                .filter(|t| !t.trim().is_empty()),
            Err(_) => None,
        },
        None => None,
    };
    let mut x = yt::to_extracted(title, channel, description, transcript);
    if let Some(id) = yt::video_id(url) {
        x.structured["video_id"] = Value::String(id);
    }
    if x.structured["has_transcript"] != Value::Bool(true) {
        x.warnings
            .push("no captions were available for this video".into());
    }
    Ok(x)
}
async fn read_text_file(path: &Path, max: u64) -> anyhow::Result<(String, bool)> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await?;
    let len = file.metadata().await?.len();
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).await?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), len > max))
}

/// The switches of one read, as the caller of [`read`] chooses them.
#[derive(Clone, Copy)]
pub(super) struct Reading<'a> {
    /// `false` for a library save: texts, links and locations are still read, stored files are not.
    pub extract_files: bool,
    /// A transcript the phone already made.
    pub on_device: Option<&'a str>,
    /// The language the owner writes in; empty leaves it to the handler.
    pub lang: &'a str,
    /// `false` skips the long-document summary: a chat turn reading a Drive file has no time for
    /// it, and gets the passages it needs instead.
    pub summarize: bool,
    /// The owner's own words beside this share (`job.note`, the turn's question, "" when there are
    /// none): one of the rules that mark a picture private reads them.
    pub note: &'a str,
    /// Where the file stands when this machine has the owner's own copy (a library read, a local file).
    /// A share's upload has no such path, and a work copy in the share directory says nothing about the
    /// trees the secret keeper owns: `None` leaves the path this read works on.
    pub source: Option<&'a Path>,
    /// The origin fact (findings 1, 2 and 3): whether the owner himself handed this file's picture over
    /// in the turn being answered. `true` only for a share from the owner's own app or chat (`process_parts`).
    /// A picture read from the library, a drive file, a messaging bridge, a scanned page of a document
    /// that is not itself such a share, or a notebook is `false`, and its bytes stay on this machine.
    /// There is no default that means "handed over": a caller that does not set it stays local.
    pub from_owner_share: bool,
    /// The collector of the share this read belongs to, or [`ShareTiming::silent`] for one that
    /// belongs to none.
    pub timing: &'a ShareTiming,
}

/// Read one part with the handler its kind routes to; [`Reading`] holds the switches the caller
/// sets, and the timing its phases go into.
pub(super) async fn read(
    st: &AppState,
    dir: &Path,
    part: &mut Part,
    reading: &Reading<'_>,
) -> anyhow::Result<Extracted> {
    let Reading {
        extract_files,
        on_device,
        lang,
        summarize,
        note,
        source,
        from_owner_share,
        timing,
    } = *reading;
    if let Some(text) = &part.text {
        let mut x = Extracted::new("text");
        x.text = text.clone();
        return Ok(x);
    }
    if part.attachment.kind == "location" {
        let mut x = Extracted::new("location");
        x.text = location(part.attachment.url.as_deref().unwrap_or(""));
        x.title = part.attachment.name.clone();
        return Ok(x);
    }
    if part.attachment.kind == "link" && part.path.is_none() {
        let url = part.attachment.url.clone().context("missing URL")?;
        if super::handlers::youtube::video_id(&url).is_some() {
            let x = youtube(st, &url, lang).await?;
            if let Some(t) = &x.title {
                part.attachment.name = Some(clip(t, 200));
            }
            return Ok(x);
        }
        let phase = timing.begin("download", true);
        let fetched = download(st, &url).await;
        let out = Outcome::of(&fetched);
        let got = fetched.as_ref().map_or(0, |(b, _)| b.len());
        phase.finish(out, Sizes::bytes(got as u64));
        let (bytes, mime) = fetched?;
        if mime.starts_with("image/") || mime.starts_with("application/pdf") {
            let ext = if mime.starts_with("image/") {
                "jpg"
            } else {
                "pdf"
            };
            let path = dir.join(format!("fetched-{}.{}", uuid::Uuid::new_v4(), ext));
            tokio::fs::write(&path, &bytes).await?;
            part.path = Some(path);
            part.attachment.mime = Some(mime);
            part.attachment.bytes = Some(bytes.len() as u64);
        } else {
            let input = String::from_utf8_lossy(&bytes);
            let (title, text) = html_text(&input);
            let mut x = Extracted::new("link");
            if !title.is_empty() {
                part.attachment.name = Some(clip(&title, 200));
                x.title = Some(title.clone());
            }
            x.text = clip(&format!("{title}\n{text}"), MAX_TEXT);
            x.structured = serde_json::json!({
                "url": url,
                "host": reqwest::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_owned)),
            });
            return Ok(x);
        }
    }
    let path = part.path.clone().context("missing file")?;
    let name = part.attachment.name.clone().unwrap_or_default();
    let mime = part.attachment.mime.clone().unwrap_or_default();
    let routed = {
        let (path, name, mime) = (path.clone(), name.clone(), mime.clone());
        let voice = part.attachment.kind == "voice";
        tokio::task::spawn_blocking(move || super::router::route_for(&path, &name, &mime, voice))
            .await?
    };
    let ext = Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !extract_files {
        let mut x = Extracted::new(routed);
        x.text = "Original saved in the Shared album.".into();
        return Ok(x);
    }
    let blocking = |f: fn(&Path, &str) -> anyhow::Result<Extracted>| {
        let (path, arg) = (
            path.clone(),
            if routed == "code" {
                name.clone()
            } else {
                ext.clone()
            },
        );
        tokio::task::spawn_blocking(move || f(&path, &arg))
    };
    let mut x = match routed {
        "image" => {
            image(
                st,
                &path,
                source,
                note,
                &name,
                from_owner_share,
                timing,
                st.model.as_ref(),
                super::vision::Route::Share,
            )
            .await?
        }
        "pdf" => {
            pdf(
                st,
                &path,
                note,
                from_owner_share,
                st.model.as_ref(),
                super::vision::Route::Share,
            )
            .await?
        }
        "document" | "slides" => {
            let p = path.clone();
            let mut x = Extracted::new(routed);
            x.text = tokio::task::spawn_blocking(move || document(&p)).await??;
            x.title = x
                .text
                .lines()
                .map(|l| l.trim_start_matches(['#', ' ']))
                .find(|l| l.chars().count() >= 3)
                .map(|l| clip(l, 120));
            if super::structured::looks_like_invoice(&x.text) {
                // The fields come from the local text model, and a picture read earlier in the share may
                // still be holding the GPU lease it needs.
                lease_back(st).await;
                let fields = super::structured::invoice(st.model.as_ref(), &x.text)
                    .await
                    .unwrap_or(Value::Null);
                if !fields.is_null() {
                    x.subtype = Some("invoice".into());
                    x.structured = fields;
                }
            }
            x
        }
        "sheet" => blocking(super::handlers::sheet::read_sheet).await??,
        "code" => blocking(super::handlers::code::read_code).await??,
        "archive" => blocking(super::handlers::archive::list_archive).await??,
        "calendar" | "contact" | "text" => {
            let (text, cut) = read_text_file(&path, 2 * 1024 * 1024).await?;
            let mut x = match routed {
                "calendar" => super::handlers::ics::parse_ics(&text),
                "contact" => super::handlers::vcf::parse_vcf(&text),
                _ => {
                    let mut x = Extracted::new("text");
                    x.title = text
                        .lines()
                        .map(|l| l.trim_start_matches(['#', ' ']))
                        .find(|l| l.chars().count() >= 3)
                        .map(|l| clip(l, 120));
                    x.text = text;
                    x
                }
            };
            if cut {
                x.warnings.push("only the first 2 MB were read".into());
            }
            x
        }
        "audio" => audio(st, &path, on_device, part.attachment.kind == "voice").await?,
        "video" => video(st, &path, on_device, timing).await?,
        _ => {
            let mut x = Extracted::new("other");
            let size = tokio::fs::metadata(&path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            let mut head = vec![0u8; 16];
            if let Ok(mut f) = std::fs::File::open(&path) {
                let n = f.read(&mut head).unwrap_or(0);
                head.truncate(n);
            }
            let magic: String = head.iter().map(|b| format!("{b:02x}")).collect();
            x.text = format!(
                "A file Lucina has no reader for: name {name}, type {}, {size} bytes, first bytes {magic}.",
                if mime.is_empty() { "unknown" } else { &mime }
            );
            x.structured = serde_json::json!({ "mime": mime, "bytes": size, "magic": magic, "extension": ext });
            x
        }
    };
    if x.title.is_none() {
        x.title = Some(name.clone());
    }
    if summarize
        && x.subtype.as_deref() != Some("voice")
        && x.text.chars().count() > super::structured::SUMMARY_FROM_CHARS
        && x.summary.is_none()
    {
        // Summaries are for the owner: English or Danish, never Italian (the caption track above still
        // follows the video's language).
        let summary_lang = if lang == "it" { "en" } else { lang };
        // The summary is a local text-model call: an image read above may still hold the GPU lease, so
        // hand it back first (a remote provider leaves it be — the release only acts on a local model).
        lease_back(st).await;
        // One line for the whole summary, whose model calls are inside it.
        let phase = timing.begin("summary", true);
        let summarized =
            super::structured::summarize(st.model.as_ref(), &x.text, summary_lang).await;
        phase.finish(
            Outcome::of(&summarized),
            Sizes::chars(summarized.as_ref().ok().map_or(0, |s| s.chars().count())),
        );
        match summarized {
            Ok(s) => x.summary = Some(s),
            Err(e) => x.warnings.push(format!("summary failed: {e}")),
        }
    }
    Ok(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_turned_only_on_a_sure_reading() {
        let osd = |r: u32, c: f64| {
            format!(
                "Page number: 0\nOrientation in degrees: {r}\nRotate: {r}\nOrientation confidence: {c}\nScript: Latin\n"
            )
        };
        assert_eq!(osd_rotation(&osd(180, 10.15)), Some(180));
        assert_eq!(osd_rotation(&osd(90, 10.66)), Some(90));
        assert_eq!(osd_rotation(&osd(0, 11.7)), None, "already upright");
        assert_eq!(osd_rotation(&osd(180, 1.2)), None, "a guess");
        assert_eq!(osd_rotation(""), None);
    }

    #[test]
    fn the_close_reading_crops_to_the_text() {
        let head = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n";
        let page = "1\t1\t0\t0\t0\t0\t0\t0\t1000\t1000\t-1\t\n";
        let word = |x: i64, y: i64, conf: i64, t: &str| {
            format!("5\t1\t1\t1\t1\t1\t{x}\t{y}\t50\t20\t{conf}\t{t}\n")
        };
        let many = |n: usize| {
            (0..n)
                .map(|i| word(300 + i as i64 * 10, 300, 90, "word"))
                .collect::<String>()
        };
        let (x, y, w, h) = text_box(&format!("{head}{page}{}", many(10))).unwrap();
        assert_eq!((x, y), (260, 260), "with a margin");
        assert!(w < 400 && h < 200, "{w}x{h}");
        assert_eq!(
            text_box(&format!("{head}{page}{}", many(3))),
            None,
            "too little text"
        );
        let low: String = (0..10).map(|_| word(300, 300, 5, "zzz")).collect();
        assert_eq!(
            text_box(&format!("{head}{page}{low}")),
            None,
            "low confidence is not text"
        );
        let spread = format!(
            "{head}{page}{}{}{}",
            many(8),
            word(0, 0, 90, "top"),
            word(950, 980, 90, "end")
        );
        assert_eq!(text_box(&spread), None, "text fills the picture");
    }
    use std::io::Write;

    #[test]
    fn locations() {
        assert!(is_location("geo:55.6,12.5?q=Home"));
        assert!(is_location("https://maps.apple.com/?ll=55.6,12.5&q=Home"));
        assert!(is_location("https://www.google.com/maps?q=Rome"));
        assert!(!is_location("https://evilgoogle.com/maps"));
        assert!(location("https://maps.apple.com/?ll=55.6,12.5&q=Home").contains("q: Home"));
    }
    #[test]
    fn ssrf_addresses() {
        for ip in [
            "0.0.0.0",
            "10.0.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.1.1",
            "172.31.255.255",
            "192.168.1.1",
            "100.64.0.1",
            "100.107.164.33",
            "100.127.255.255",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:192.168.1.2",
            "::ffff:100.107.164.33",
            "::127.0.0.1",
            "2002:7f00:1::",
            "64:ff9b::7f00:1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "1.1.1.1",
            "100.63.255.255",
            "100.128.0.1",
            "172.32.0.1",
            "2606:4700:4700::1111",
            "::ffff:8.8.8.8",
        ] {
            assert!(public_ip(ip.parse().unwrap()), "{ip}");
        }
    }
    #[test]
    fn readable_html() {
        let (title, text) = html_text(
            "<html><head><title>Test &amp; page</title><meta name='description' content='A description'><meta property='og:title' content='Social title'><style>hide me</style></head><body><nav>nav garbage</nav><main><h1>Hello</h1><p>World &amp; friends</p></main><script>bad code</script><footer>footer garbage</footer></body></html>",
        );
        assert_eq!(title, "Test & page");
        assert!(
            text.contains("A description")
                && text.contains("Hello")
                && text.contains("World & friends")
                && text.contains("Social title")
        );
        for s in ["hide me", "nav garbage", "bad code", "footer garbage"] {
            assert!(!text.contains(s));
        }
    }
    #[test]
    fn office_xml() {
        for (name, contents, expected) in [
            (
                "word/document.xml",
                "<w:document><w:p><w:r><w:t>Hello &amp; document</w:t></w:r></w:p></w:document>",
                "Hello & document",
            ),
            (
                "xl/sharedStrings.xml",
                "<sst><si><t>Apples</t></si><si><t>Milk</t></si></sst>",
                "Apples\nMilk",
            ),
        ] {
            let temp = tempfile::NamedTempFile::new().unwrap();
            let mut zip = zip::ZipWriter::new(temp.reopen().unwrap());
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(contents.as_bytes()).unwrap();
            zip.finish().unwrap();
            assert_eq!(document(temp.path()).unwrap().trim(), expected);
        }
    }
    #[test]
    fn word_headings_and_slides() {
        let xml = r#"<w:document><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Contratto</w:t></w:r></w:p><w:p><w:r><w:t>Canone &amp; spese</w:t></w:r><w:r><w:tab/><w:t>€ 900</w:t></w:r></w:p></w:body></w:document>"#;
        assert_eq!(
            structured_xml_text(xml),
            "# Contratto\nCanone & spese € 900"
        );
        let temp = tempfile::NamedTempFile::new().unwrap();
        let mut zip = zip::ZipWriter::new(temp.reopen().unwrap());
        for (name, title) in [
            ("ppt/slides/slide10.xml", "Ten"),
            ("ppt/slides/slide2.xml", "Two"),
        ] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(
                format!("<p:sld><a:p><a:r><a:t>{title}</a:t></a:r></a:p></p:sld>").as_bytes(),
            )
            .unwrap();
        }
        zip.finish().unwrap();
        let text = document(temp.path()).unwrap();
        assert!(
            text.find("## Slide 2").unwrap() < text.find("## Slide 10").unwrap(),
            "{text}"
        );
        assert!(text.contains("Two") && text.contains("Ten"));
    }
    pub(super) fn small_pdf(path: &Path) {
        use lopdf::content::{Content, Operation};
        use lopdf::{dictionary, Object, Stream};
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(
            dictionary! {"Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica"},
        );
        let resources = doc.add_object(dictionary! {"Font" => dictionary! {"F1" => font}});
        let content = Content {
            operations: vec![
                Operation::new("BT", vec![]),
                Operation::new("Tf", vec!["F1".into(), 12.into()]),
                Operation::new("Td", vec![20.into(), 100.into()]),
                Operation::new("Tj", vec![Object::string_literal("Hello PDF document")]),
                Operation::new("ET", vec![]),
            ],
        };
        let content = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page = doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id, "Contents" => content, "Resources" => resources, "MediaBox" => vec![0.into(),0.into(),300.into(),300.into()]});
        doc.objects.insert(
            pages_id,
            Object::Dictionary(
                dictionary! {"Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1},
            ),
        );
        let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }
    #[tokio::test]
    async fn pdf_text_layer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.pdf");
        small_pdf(&path);
        let st = crate::AppState::build(crate::Config::for_data_dir(dir.path()), None).unwrap();
        let x = pdf(
            &st,
            &path,
            "",
            false,
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert!(x.text.contains("PDF, 1 pages"), "{}", x.text);
        assert!(x.text.contains("Hello PDF document"), "{}", x.text);
        assert_eq!(x.title.as_deref(), Some("Hello PDF document"));
        assert!(x.subtype.is_none() && x.structured.is_null());
    }

    #[tokio::test]
    async fn a_close_reading_lost_with_the_server_reaches_the_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let st = crate::AppState::build(crate::Config::for_data_dir(dir.path()), None).unwrap();
        // No vision URL and no server in the slot: the careful read of the small print cannot run.
        // The description came from a server that is now gone (an idle stop, a lease given back).
        let mut x = Extracted::new("image");
        let jpg = dir.path().join("x.vision.jpg");
        image_close(
            &st,
            &mut x,
            "a receipt photo",
            "OCR",
            &jpg,
            ShareTiming::silent(),
            crate::share::vision::Route::Share,
        )
        .await;
        assert!(
            x.warnings.iter().any(|w| w.contains("close reading")),
            "the lost close reading is a warning the owner sees, not only a log line: {:?}",
            x.warnings
        );
        assert!(x.text.contains("Vision: a receipt photo"), "{}", x.text);
    }

    /// Review findings 1, 2, 10 and 12, at a production call site: what a part keeps is
    /// only what was read. The named sources are rendered when the share's message is
    /// built, so nothing derived is stored or indexed, and no clip can cut the list away.
    #[tokio::test]
    async fn an_image_part_keeps_only_what_was_read() {
        let dir = tempfile::tempdir().unwrap();
        let st = crate::AppState::build(crate::Config::for_data_dir(dir.path()), None).unwrap();
        let mut x = Extracted::new("image");
        image_close(
            &st,
            &mut x,
            "a screenshot of a repository page",
            "github.com/ggerganov/llama.cpp",
            &dir.path().join("x.vision.jpg"),
            ShareTiming::silent(),
            crate::share::vision::Route::Share,
        )
        .await;
        assert!(
            x.text.contains("github.com/ggerganov/llama.cpp"),
            "the read text stays: {}",
            x.text
        );
        assert!(
            !x.text.contains("[named in the source]"),
            "a derived line must not be folded into stored, indexed text: {}",
            x.text
        );
    }

    /// The release through a real call site: the read of a long document summarizes with the local text
    /// model, which — as in the incident — cannot answer while a vision server still holds the GPU lease.
    /// Delete the `lease_back` above the summary and this fails on its 503.
    #[tokio::test]
    async fn the_read_of_a_long_document_gives_the_lease_back_before_it_asks_the_text_model() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        let line = "Notes from the meeting, one line after another, with figures and follow-ups.\n";
        std::fs::write(&path, line.repeat(180)).unwrap();
        let (child, pid) = test_support::server_child();
        let scripted = lucina_llm::ScriptedModel::new();
        for _ in 0..4 {
            scripted.push_text("- the document, in four bullets");
        }
        let model = std::sync::Arc::new(test_support::Contended {
            holding: pid,
            after: scripted,
        });
        let mut cfg = crate::Config::for_data_dir(dir.path());
        cfg.model_provider = crate::ModelProvider::DeepSeek;
        for provider in [&mut cfg.deepseek, &mut cfg.mistral, &mut cfg.raffy] {
            provider.base_url = "http://127.0.0.1:11434/v1".into();
        }
        let st = crate::AppState::build(cfg, Some(model)).unwrap();
        // A vision server left standing on the lease by the picture read earlier in the same share.
        test_support::hold_server(&st, child, Some(pid as i32), true).await;
        let mut part = Part::new(crate::share::Attachment {
            kind: "document".into(),
            name: Some("notes.txt".into()),
            mime: Some("text/plain".into()),
            ..Default::default()
        });
        part.path = Some(path);
        let x = read(
            &st,
            dir.path(),
            &mut part,
            &Reading {
                extract_files: true,
                on_device: None,
                lang: "en",
                summarize: true,
                note: "",
                source: None,
                from_owner_share: false,
                timing: ShareTiming::silent(),
            },
        )
        .await
        .unwrap();
        assert!(
            !test_support::alive(pid),
            "the server that held the lease is gone when the summary is asked"
        );
        assert!(
            super::super::vision::running(&st).await.is_none(),
            "and it is out of the slot"
        );
        assert_eq!(
            x.summary.as_deref(),
            Some("- the document, in four bullets"),
            "the freed GPU answers the text model: {:?}",
            x.warnings
        );
    }

    /// S-c: the lease goes back right before the text model is asked, not after every picture. Two pictures
    /// of a share, nothing asking the text model between them: the second finds the first one's server
    /// still up, so the GPU is not cold-started per picture.
    #[tokio::test]
    async fn two_pictures_use_one_vision_server_when_nothing_asks_the_text_model_between() {
        use crate::share::vision::test_support;
        use wiremock::matchers::{method, path as url_path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let dir = tempfile::tempdir().unwrap();
        let vision = MockServer::start().await;
        Mock::given(method("POST"))
            .and(url_path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{"message": {"content": "CATEGORY: photo\nA white square."}}]
            })))
            .mount(&vision)
            .await;
        let mut cfg = crate::Config::for_data_dir(dir.path());
        cfg.model_provider = crate::ModelProvider::DeepSeek;
        for provider in [&mut cfg.deepseek, &mut cfg.mistral, &mut cfg.raffy] {
            provider.base_url = "http://127.0.0.1:11434/v1".into();
        }
        let st = crate::AppState::build(
            cfg,
            Some(std::sync::Arc::new(lucina_llm::ScriptedModel::new())),
        )
        .unwrap();
        let (child, pid) = test_support::server_child();
        test_support::hold_server_at(&st, child, Some(pid as i32), true, &vision.uri()).await;
        let mut pictures = Vec::new();
        for name in ["one.png", "two.png"] {
            let file = dir.path().join(name);
            let made = std::process::Command::new("convert")
                .args(["-size", "64x64", "xc:white"])
                .arg(&file)
                .status()
                .unwrap();
            assert!(made.success());
            pictures.push(file);
        }
        let first = image(
            &st,
            &pictures[0],
            None,
            "",
            "one.png",
            false,
            ShareTiming::silent(),
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert!(first.text.contains("A white square"), "{}", first.text);
        assert!(
            test_support::alive(pid),
            "the first picture handed the lease back with nothing asking the text model"
        );
        let second = image(
            &st,
            &pictures[1],
            None,
            "",
            "two.png",
            false,
            ShareTiming::silent(),
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert!(second.text.contains("A white square"), "{}", second.text);
        assert!(test_support::alive(pid));
        assert_eq!(
            vision.received_requests().await.unwrap().len(),
            2,
            "both pictures were read by the one server"
        );
    }

    /// Whisper needs the card: the lease is given back before a clip is transcribed.
    #[tokio::test]
    async fn the_lease_is_back_before_a_clip_is_transcribed() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let (child, pid) = test_support::server_child();
        let mut cfg = crate::Config::for_data_dir(dir.path());
        cfg.model_provider = crate::ModelProvider::DeepSeek;
        for provider in [&mut cfg.deepseek, &mut cfg.mistral, &mut cfg.raffy] {
            provider.base_url = "http://127.0.0.1:11434/v1".into();
        }
        // The real Whisper is never started: the binary does not exist.
        cfg.share.whisper.cli = dir.path().join("no-such-whisper");
        cfg.share.whisper_short = None;
        let st = crate::AppState::build(
            cfg,
            Some(std::sync::Arc::new(lucina_llm::ScriptedModel::new())),
        )
        .unwrap();
        test_support::hold_server(&st, child, Some(pid as i32), true).await;
        let clip = dir.path().join("tone.wav");
        let made = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
            ])
            .arg(&clip)
            .output()
            .unwrap();
        assert!(made.status.success());
        assert!(transcribe(&st, &clip, false).await.is_err());
        assert!(!test_support::alive(pid), "the lease was kept for Whisper");
    }

    /// A picture big enough that the whole read runs (a small one is described by its own short path).
    fn drawn(dir: &Path, name: &str) -> std::path::PathBuf {
        let file = dir.join(name);
        let made = std::process::Command::new("convert")
            .args(["-size", "900x600", "xc:white"])
            .args(["-fill", "red", "-draw", "rectangle 100,100 400,400"])
            .args([
                "-fill",
                "black",
                "-pointsize",
                "72",
                "-annotate",
                "+80+520",
                "TOTAL",
            ])
            .arg(&file)
            .status()
            .unwrap();
        assert!(made.success(), "the test picture was not made");
        file
    }

    /// Wanted behaviour 4: whoever read the picture, the stored reading has this one shape and the record
    /// says who read it.
    #[tokio::test]
    async fn the_reading_has_the_same_shape_whichever_reader_read_it() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = test_support::local_reader().await;
        let cli = test_support::fake_cli(dir.path(), "reads", &test_support::marker_line("0"));
        let picture = drawn(dir.path(), "qoder-read.png");
        let st = test_support::app_with_qoder(&dir, &cli.0, &local.uri(), true, 20);
        let read = image(
            &st,
            &picture,
            None,
            "",
            "receipt-photo.png",
            true,
            ShareTiming::silent(),
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(read.reader.as_deref(), Some("qoder"));
        assert_eq!(read.kind, "image");
        assert!(
            read.text
                .starts_with("Vision: A red rectangle with the word TOTAL beside it."),
            "{}",
            read.text
        );
        assert!(
            read.text
                .contains("Close reading of the text:\nTOTAL 12.50\nOCR text:\n"),
            "{}",
            read.text
        );
        assert_eq!(
            local.received_requests().await.unwrap().len(),
            0,
            "the card stayed asleep"
        );
        assert_eq!(test_support::kept(&dir.path().join("vision-qoder")), 0);

        let local_picture = drawn(dir.path(), "local-read.png");
        let st = test_support::app_with_qoder(&dir, &cli.0, &local.uri(), false, 20);
        let kept = image(
            &st,
            &local_picture,
            None,
            "",
            "receipt-photo.png",
            true,
            ShareTiming::silent(),
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(kept.reader.as_deref(), Some("local"));
        assert_eq!(kept.kind, "image");
        assert!(
            kept.text
                .starts_with("Vision: A red rectangle on a white ground."),
            "{}",
            kept.text
        );
        assert!(kept.text.contains("\nOCR text:\n"), "{}", kept.text);
        assert!(
            !local.received_requests().await.unwrap().is_empty(),
            "the off setting reads the picture here"
        );
        let both = |text: &str| {
            let head = text.split_once("\nOCR text:\n").unwrap().0;
            let mut lines = head.lines();
            lines.next().unwrap().starts_with("Vision: ")
                && match lines.next() {
                    None => true,
                    Some(second) => second == "Close reading of the text:",
                }
        };
        assert!(both(&read.text), "{}", read.text);
        assert!(both(&kept.text), "{}", kept.text);
    }

    /// Wanted behaviour 1 at the level the record is made: a private picture is read here, and the fake
    /// Qoder of the test is never run.
    #[tokio::test]
    async fn a_picture_the_owner_marked_private_is_read_here_from_the_extract_too() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = test_support::local_reader().await;
        let cli = test_support::fake_cli(
            dir.path(),
            "never-runs",
            &test_support::cli_line("CATEGORY: photo\nNothing.", "0"),
        );
        let st = test_support::app_with_qoder(&dir, &cli.0, &local.uri(), true, 20);
        let picture = drawn(dir.path(), "private.png");
        let read = image(
            &st,
            &picture,
            None,
            "keep this private",
            "holiday-photo.png",
            true,
            ShareTiming::silent(),
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(read.reader.as_deref(), Some("local"));
        assert!(
            !cli.1.exists(),
            "the fake qodercli was not run for a private picture"
        );
        assert_eq!(test_support::kept(&dir.path().join("vision-qoder")), 0);
        assert!(read.text.starts_with("Vision: "), "{}", read.text);
    }

    /// A PDF whose only page is one JPEG: no text layer, so its read goes through the page-image path.
    fn scanned_pdf(path: &Path, jpeg: &Path) {
        use lopdf::{dictionary, Object, Stream};
        let bytes = std::fs::read(jpeg).unwrap();
        let mut doc = lopdf::Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let image = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject", "Subtype" => "Image", "Filter" => "DCTDecode",
                "Width" => 900, "Height" => 600, "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            bytes,
        ));
        let xobjects = doc.add_object(dictionary! { "Im1" => image });
        let resources = doc.add_object(dictionary! { "XObject" => xobjects });
        let contents = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => contents,
            "Resources" => resources,
            "MediaBox" => vec![0.into(), 0.into(), 900.into(), 600.into()],
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    /// Finding 3: the owner's words and the origin of the file ride along into a scanned page, and the
    /// reader that read it is the record's.
    #[tokio::test]
    async fn a_scanned_page_keeps_the_owners_words_the_origin_and_the_reader() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = test_support::local_reader().await;
        let page = drawn(dir.path(), "page.jpg");

        // His own share, and his own words about it: the page is read here, and says so.
        let (cli, log) = test_support::fake_cli(
            dir.path(),
            "private",
            &test_support::cli_line(test_support::QODER_ANSWER, "0"),
        );
        let st = test_support::app_with_qoder(&dir, &cli, &local.uri(), true, 20);
        let file = dir.path().join("holiday.pdf");
        scanned_pdf(&file, &page);
        let x = pdf(
            &st,
            &file,
            "keep this private",
            true,
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(
            x.reader.as_deref(),
            Some("local"),
            "the page read threw the reader away"
        );
        assert!(!log.exists(), "the owner's words never reached the page");

        // The same page of the same kind of share, with nothing to say about it: Qoder reads it.
        let (cli, log) = test_support::fake_cli(
            dir.path(),
            "plain",
            &test_support::cli_line(test_support::QODER_ANSWER, "0"),
        );
        let st = test_support::app_with_qoder(&dir, &cli, &local.uri(), true, 20);
        let file = dir.path().join("holiday2.pdf");
        scanned_pdf(&file, &page);
        let x = pdf(
            &st,
            &file,
            "what did I spend",
            true,
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(x.reader.as_deref(), Some("qoder"));
        assert!(log.exists(), "a page of his own share was not offered");

        // A page of a file that was not handed over — a notebook, a library document — stays home even
        // with the very same words beside it.
        let (cli, log) = test_support::fake_cli(
            dir.path(),
            "never",
            &test_support::cli_line(test_support::QODER_ANSWER, "0"),
        );
        let st = test_support::app_with_qoder(&dir, &cli, &local.uri(), true, 20);
        let file = dir.path().join("holiday3.pdf");
        scanned_pdf(&file, &page);
        let x = pdf(
            &st,
            &file,
            "keep this private",
            false,
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(x.reader.as_deref(), Some("local"));
        assert!(!log.exists(), "a page nobody handed over reached the cloud");
    }

    /// Finding 9: the copy that leaves carries the pixels and nothing else. A picture with a GPS block,
    /// a device and a capture time is handed over with none of them.
    #[tokio::test]
    async fn the_copy_handed_to_the_cloud_carries_no_metadata() {
        use crate::share::vision::test_support;
        let dir = tempfile::tempdir().unwrap();
        let local = test_support::local_reader().await;
        let exif = dir.path().join("exif-report");
        // The fake CLI is asked to write what the picture it received says about itself, out to a file
        // of the test's, because the copy it reads is gone the moment the call ends.
        let body = format!(
            r#"if [ -n "$att" ] && [ -f "$att" ]; then exiftool -G1 -a -s "$att" > "{exif}" 2>&1; fi
{line}"#,
            exif = exif.display(),
            line = test_support::cli_line(test_support::QODER_ANSWER, "0")
        );
        let (cli, _) = test_support::fake_cli(dir.path(), "qodercli", &body);
        let st = test_support::app_with_qoder(&dir, &cli, &local.uri(), true, 20);
        let picture = drawn(dir.path(), "holiday.jpg");
        let tagged = std::process::Command::new("exiftool")
            .args([
                "-overwrite_original",
                "-GPSLatitude=55.6761",
                "-GPSLongitude=12.5683",
                "-GPSLatitudeRef=N",
                "-GPSLongitudeRef=E",
                "-Make=Nikon",
                "-Model=D850",
                "-DateTimeOriginal=2026:07:11 14:03:22",
            ])
            .arg(&picture)
            .status()
            .unwrap();
        assert!(tagged.success(), "the test picture was not tagged");
        let original = String::from_utf8_lossy(
            &std::process::Command::new("exiftool")
                .arg(&picture)
                .output()
                .unwrap()
                .stdout,
        )
        .into_owned();
        assert!(
            original.contains("GPS Latitude"),
            "the picture the test made has no location to lose: {original}"
        );

        let x = image(
            &st,
            &picture,
            None,
            "",
            "holiday.jpg",
            true,
            ShareTiming::silent(),
            st.model.as_ref(),
            crate::share::vision::Route::Share,
        )
        .await
        .unwrap();
        assert_eq!(x.reader.as_deref(), Some("qoder"), "the cloud never saw it");
        let sent = std::fs::read_to_string(&exif).unwrap();
        for word in [
            "GPS",
            "Latitude",
            "Longitude",
            "Make",
            "Model",
            "DateTimeOriginal",
        ] {
            assert!(!sent.contains(word), "{word} rode along: {sent}");
        }
    }
}
