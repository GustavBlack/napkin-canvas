//! Local Google Fonts installer and cache for `napkin-canvas`.
//!
//! Local artboards render completely offline inside Blitz (`FileNetProvider` rejects `http://` and
//! `https://`), so web fonts must be fetched once into `<data_dir>/fonts/` and referenced via
//! relative CSS paths.
//!
//! ## Format & User-Agent choice
//!
//! `blitz-dom 0.3.0-beta.7` (with the `woff` feature enabled) supports `.ttf`, `.otf`, `.woff`,
//! and `.woff2` (via `wuff`), **but** its `@font-face` descriptor pipeline (`FaceDescriptors`)
//! only registers `font-family`, `font-weight`, `font-style`, and `font-stretch`—it does not
//! filter faces by `unicode-range`.
//!
//! Modern browser User-Agents cause Google Fonts CSS2 to split every weight into 6+ separate
//! `unicode-range` `.woff2` subsets (`cyrillic-ext`, `cyrillic`, `greek`, `vietnamese`,
//! `latin-ext`, `latin`). Using `User-Agent: Mozilla/4.0` instead makes Google Fonts CSS2 serve a
//! single full-Unicode static `.ttf` per `(weight, style)` containing both Latin and Cyrillic
//! glyphs (verified empirically on Manrope, Inter, Roboto, and Playfair Display), with no
//! `unicode-range` ambiguity in Blitz/Parley and direct TrueType embedding in Skia PDF exports.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use regex::{Captures, Regex};
use reqwest::StatusCode;
use reqwest::header::USER_AGENT;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;
use uuid::Uuid;

use crate::ServerError;

/// Default weights fetched when the caller does not specify any (or after filtering invalid ones).
pub const DEFAULT_WEIGHTS: &[u16] = &[400, 500, 600, 700];

/// Legacy User-Agent that instructs Google Fonts CSS2 to return one full-Unicode static `.ttf`
/// per `(weight, style)` (preserving both Latin and Cyrillic) instead of `unicode-range` subsets.
const GOOGLE_FONTS_USER_AGENT: &str = "Mozilla/4.0";

/// Allowed Google Fonts hosts (SSRF guard).
const ALLOWED_HOSTS: &[&str] = &["fonts.gstatic.com", "fonts.googleapis.com"];

const MAX_FAMILY_LEN: usize = 80;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_FONT_FILES: usize = 32;
const MAX_FONT_FILE_BYTES: usize = 15 * 1024 * 1024;
const MAX_CSS_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONCURRENT_DOWNLOADS: usize = 8;

/// Directory inside `data_dir` where cached fonts, rewritten stylesheets, `all.css`, and JSON
/// manifests live.
pub fn fonts_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("fonts")
}

/// Metadata for an installed/cached font family returned by the font API and cache listing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstalledFont {
    pub family: String,
    pub slug: String,
    pub weights: Vec<u16>,
    pub italic: bool,
    pub styles: Vec<String>,
    pub css_file: String,
    pub css_path: String,
    pub css_rel_path: String,
    pub files: Vec<String>,
    pub link_tag: String,
    pub cached: bool,
}

/// On-disk JSON manifest (`<slug>.json`) shared with `canvas_html::fonts::list_fonts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FontManifest {
    family: String,
    slug: String,
    weights: Vec<u16>,
    #[serde(default)]
    italic: bool,
    #[serde(default)]
    styles: Vec<String>,
    css_file: String,
    #[serde(default)]
    files: Vec<String>,
}

/// Validates a Google Font family name and turns it into a safe lowercase filename slug.
///
/// Rules:
/// - Trimmed length must be `1..=80` ASCII characters.
/// - Rejects `..`, `/`, and `\`, and only permits ASCII alphanumeric, space, `-`, `+`, and `_`.
/// - Collapses runs of non-alphanumeric characters into `-`, lowercases, and trims `-`.
pub fn font_slug(family: &str) -> Result<String, ServerError> {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request("font family must not be empty"));
    }
    if trimmed.len() > MAX_FAMILY_LEN {
        return Err(ServerError::bad_request(format!(
            "font family `{trimmed}` exceeds maximum length of {MAX_FAMILY_LEN} characters"
        )));
    }
    if trimmed.contains("..") || trimmed.contains('/') || trimmed.contains('\\') {
        return Err(ServerError::bad_request(format!(
            "font family `{trimmed}` contains forbidden path characters"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '+' | '_'))
    {
        return Err(ServerError::bad_request(format!(
            "font family `{trimmed}` may only contain ASCII letters, digits, spaces, `-`, `+`, and `_`"
        )));
    }

    let mut slug = String::with_capacity(trimmed.len());
    let mut prev_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        return Err(ServerError::bad_request(format!(
            "font family `{trimmed}` must contain at least one alphanumeric character"
        )));
    }
    Ok(slug)
}

/// Filters font weights to CSS's valid `100..=900` range, sorts, and deduplicates them.
/// Falls back to [`DEFAULT_WEIGHTS`] if the input (or filtered result) is empty.
pub fn normalize_weights(weights: &[u16]) -> Vec<u16> {
    if weights.is_empty() {
        return DEFAULT_WEIGHTS.to_vec();
    }
    let mut normalized: Vec<u16> = weights
        .iter()
        .copied()
        .filter(|w| (100..=900).contains(w))
        .collect();
    normalized.sort_unstable();
    normalized.dedup();
    if normalized.is_empty() {
        DEFAULT_WEIGHTS.to_vec()
    } else {
        normalized
    }
}

/// Builds the Google Fonts CSS2 request URL for `family`, normalized `weights`, and `italic`.
pub fn google_fonts_css_url(
    family: &str,
    weights: &[u16],
    italic: bool,
) -> Result<Url, ServerError> {
    // Ensure the family passes the same validation rules before constructing a URL.
    font_slug(family)?;
    let trimmed = family.trim();
    let encoded_family = encode_family_query_value(trimmed);
    let normalized = normalize_weights(weights);

    let axis = if italic {
        let mut tuples = Vec::with_capacity(normalized.len() * 2);
        for w in &normalized {
            tuples.push(format!("0,{w}"));
        }
        for w in &normalized {
            tuples.push(format!("1,{w}"));
        }
        format!("ital,wght@{}", tuples.join(";"))
    } else {
        let list: Vec<String> = normalized.iter().map(ToString::to_string).collect();
        format!("wght@{}", list.join(";"))
    };

    let raw =
        format!("https://fonts.googleapis.com/css2?family={encoded_family}:{axis}&display=swap");
    Url::parse(&raw)
        .map_err(|err| ServerError::bad_request(format!("invalid Google Fonts URL `{raw}`: {err}")))
}

/// Extracts all `url(...)` targets from a CSS stylesheet in first-seen order (deduplicated).
pub fn extract_font_urls(css: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut urls = Vec::new();
    for caps in css_url_regex().captures_iter(css) {
        if let Some(raw) = capture_url(&caps) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                urls.push(trimmed.to_string());
            }
        }
    }
    urls
}

/// SSRF guard: accepts only `https://` URLs targeting `fonts.gstatic.com` or
/// `fonts.googleapis.com` on the default HTTPS port with no embedded credentials.
pub fn validate_google_font_host(raw: &str) -> Result<Url, ServerError> {
    let trimmed = raw.trim();
    let url = Url::parse(trimmed)
        .map_err(|err| ServerError::bad_request(format!("invalid font URL `{trimmed}`: {err}")))?;
    if url.scheme() != "https" {
        return Err(ServerError::bad_request(format!(
            "font URL `{trimmed}` must use https"
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ServerError::bad_request(format!(
            "font URL `{trimmed}` must not contain credentials"
        )));
    }
    if url.port().is_some() {
        return Err(ServerError::bad_request(format!(
            "font URL `{trimmed}` must use the default HTTPS port"
        )));
    }
    let Some(host) = url.host_str() else {
        return Err(ServerError::bad_request(format!(
            "font URL `{trimmed}` is missing a host"
        )));
    };
    if !ALLOWED_HOSTS.contains(&host) {
        return Err(ServerError::bad_request(format!(
            "font URL host `{host}` is not an allowed Google Fonts host"
        )));
    }
    Ok(url)
}

/// Rewrites `url(<orig>)`, `url('<orig>')`, and `url("<orig>")` occurrences whose URL is present
/// in `replacements` into `url("./<filename>")`. Unmatched `url(...)` expressions are preserved.
pub fn rewrite_css_urls(css: &str, replacements: &HashMap<String, String>) -> String {
    css_url_regex()
        .replace_all(css, |caps: &Captures<'_>| {
            if let Some(raw) = capture_url(caps) {
                let trimmed = raw.trim();
                if let Some(filename) = replacements.get(trimmed).or_else(|| replacements.get(raw))
                {
                    let rel = filename.strip_prefix("./").unwrap_or(filename.as_str());
                    return format!("url(\"./{rel}\")");
                }
            }
            caps[0].to_string()
        })
        .into_owned()
}

/// Lists every installed font manifest in `<data_dir>/fonts`, gracefully skipping corrupt entries,
/// with `css_rel_path` computed relative to `workspace_root` (falling back to `css_path`), sorted
/// by `family`.
pub fn list_cached_fonts(data_dir: &Path, workspace_root: Option<&Path>) -> Vec<InstalledFont> {
    let dir = fonts_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut fonts = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        match read_manifest(&path) {
            Some(manifest) => {
                fonts.push(installed_from_manifest(
                    manifest,
                    &dir,
                    workspace_root,
                    true,
                ));
            }
            None => {
                tracing::debug!(path = %path.display(), "ignoring unreadable or corrupt font manifest");
            }
        }
    }

    fonts.sort_by(|a, b| {
        a.family
            .to_ascii_lowercase()
            .cmp(&b.family.to_ascii_lowercase())
            .then_with(|| a.family.cmp(&b.family))
    });
    fonts
}

/// Ensures a Google Font family with the requested `weights` and `italic` flag is installed under
/// `<data_dir>/fonts/`.
///
/// - Returns immediately with `cached: true` (and zero HTTP requests) when an existing manifest
///   already covers the requested weights/italic and all CSS + font binary files exist on disk.
/// - When upgrading an already-cached font with additional weights or italic, unions the existing
///   weights/italic with the new request so previously cached variants are preserved.
/// - Downloads font assets concurrently (bounded concurrency, max 32 files, max 15 MB per file),
///   rewrites stylesheet URLs to `./<slug>-<idx>.<ext>`, writes `<slug>.css`, `<slug>.json`, and
///   regenerates `<fonts_dir>/all.css` atomically.
pub async fn install_google_font(
    data_dir: &Path,
    workspace_root: Option<&Path>,
    family: &str,
    weights: &[u16],
    italic: bool,
) -> Result<InstalledFont, ServerError> {
    let slug = font_slug(family)?;
    let family = family.trim().to_string();
    let requested_weights = normalize_weights(weights);
    let dir = fonts_dir(data_dir);
    let manifest_path = dir.join(format!("{slug}.json"));

    let existing = read_manifest(&manifest_path);
    if let Some(cached) = &existing
        && cache_satisfies(cached, &dir, &requested_weights, italic)
    {
        return Ok(installed_from_manifest(
            cached.clone(),
            &dir,
            workspace_root,
            true,
        ));
    }

    // Union with previously cached weights/italic so upgrading a font never drops existing styles.
    let (target_weights, target_italic) = match &existing {
        Some(prev) => {
            let mut merged = requested_weights.clone();
            merged.extend_from_slice(&prev.weights);
            (normalize_weights(&merged), italic || prev.italic)
        }
        None => (requested_weights, italic),
    };

    std::fs::create_dir_all(&dir).map_err(|err| {
        ServerError::internal(format!(
            "failed to create fonts directory {}: {err}",
            dir.display()
        ))
    })?;

    let css_url = google_fonts_css_url(&family, &target_weights, target_italic)?;
    validate_google_font_host(css_url.as_str())?;

    let client = build_http_client()?;
    let css_resp = client
        .get(css_url.clone())
        .header(USER_AGENT, GOOGLE_FONTS_USER_AGENT)
        .send()
        .await
        .map_err(|err| {
            ServerError::internal(format!(
                "failed to fetch Google Fonts stylesheet for `{family}`: {err}"
            ))
        })?;

    let status = css_resp.status();
    if matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND) {
        return Err(ServerError::not_found(format!(
            "Google Font `{family}` (weights {target_weights:?}) was not found"
        )));
    }
    if !status.is_success() {
        return Err(ServerError::internal(format!(
            "Google Fonts returned HTTP {} for `{family}`",
            status.as_u16()
        )));
    }
    validate_google_font_host(css_resp.url().as_str())?;

    let css_bytes = read_bounded_bytes(css_resp, MAX_CSS_BYTES, "Google Fonts CSS").await?;
    let css = String::from_utf8(css_bytes).map_err(|err| {
        ServerError::internal(format!(
            "Google Fonts stylesheet for `{family}` was not valid UTF-8: {err}"
        ))
    })?;

    let raw_urls = extract_font_urls(&css);
    if raw_urls.is_empty() {
        return Err(ServerError::not_found(format!(
            "Google Font `{family}` (weights {target_weights:?}) was not found"
        )));
    }
    if raw_urls.len() > MAX_FONT_FILES {
        return Err(ServerError::bad_request(format!(
            "Google Font `{family}` references {} font files (maximum is {MAX_FONT_FILES})",
            raw_urls.len()
        )));
    }

    let mut validated = Vec::with_capacity(raw_urls.len());
    for raw_url in raw_urls {
        let parsed = validate_google_font_host(&raw_url)?;
        validated.push((raw_url, parsed));
    }

    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
    let mut join_set: JoinSet<Result<(usize, String, String), ServerError>> = JoinSet::new();

    for (idx, (raw_url, parsed_url)) in validated.into_iter().enumerate() {
        let client = client.clone();
        let dir = dir.clone();
        let slug = slug.clone();
        let sem = Arc::clone(&semaphore);
        join_set.spawn(async move {
            let _permit = sem
                .acquire_owned()
                .await
                .map_err(|_| ServerError::internal("font download semaphore closed"))?;

            let resp = client
                .get(parsed_url.clone())
                .header(USER_AGENT, GOOGLE_FONTS_USER_AGENT)
                .send()
                .await
                .map_err(|err| {
                    ServerError::internal(format!(
                        "failed to download font asset `{raw_url}`: {err}"
                    ))
                })?;

            if !resp.status().is_success() {
                return Err(ServerError::internal(format!(
                    "font asset `{raw_url}` returned HTTP {}",
                    resp.status().as_u16()
                )));
            }
            validate_google_font_host(resp.url().as_str())?;

            let bytes = read_bounded_bytes(resp, MAX_FONT_FILE_BYTES, &raw_url).await?;
            let ext = detect_font_extension(&parsed_url, &bytes);
            let filename = format!("{slug}-{idx}.{ext}");
            write_atomic_bytes(&dir.join(&filename), &bytes)?;
            Ok((idx, raw_url, filename))
        });
    }

    let mut downloaded = Vec::new();
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok(item)) => downloaded.push(item),
            Ok(Err(err)) => {
                join_set.abort_all();
                return Err(err);
            }
            Err(join_err) => {
                join_set.abort_all();
                return Err(ServerError::internal(format!(
                    "font download task failed: {join_err}"
                )));
            }
        }
    }
    downloaded.sort_by_key(|(idx, _, _)| *idx);

    let mut replacements = HashMap::with_capacity(downloaded.len());
    let mut files = Vec::with_capacity(downloaded.len());
    for (_, raw_url, filename) in downloaded {
        replacements.insert(raw_url, filename.clone());
        files.push(filename);
    }

    let css_file = format!("{slug}.css");
    let rewritten_css = rewrite_css_urls(&css, &replacements);
    write_atomic_bytes(&dir.join(&css_file), rewritten_css.as_bytes())?;

    let manifest = FontManifest {
        family,
        slug: slug.clone(),
        weights: target_weights,
        italic: target_italic,
        styles: styles_for(target_italic),
        css_file,
        files,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|err| {
        ServerError::internal(format!("failed to serialize font manifest `{slug}`: {err}"))
    })?;
    write_atomic_bytes(&manifest_path, &manifest_bytes)?;

    // Best-effort cleanup of stale font files left over from an earlier cached version.
    if let Some(prev) = existing {
        for old_file in prev.files {
            if is_safe_filename(&old_file) && !manifest.files.contains(&old_file) {
                let _ = std::fs::remove_file(dir.join(old_file));
            }
        }
    }

    write_all_css(&dir)?;

    Ok(installed_from_manifest(
        manifest,
        &dir,
        workspace_root,
        false,
    ))
}

fn css_url_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"(?i)url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s"']+))\s*\)"#)
            .expect("valid css url regex")
    })
}

fn capture_url<'a>(caps: &'a Captures<'a>) -> Option<&'a str> {
    caps.get(1)
        .or_else(|| caps.get(2))
        .or_else(|| caps.get(3))
        .map(|m| m.as_str())
}

fn encode_family_query_value(family: &str) -> String {
    let mut out = String::with_capacity(family.len());
    for ch in family.chars() {
        match ch {
            ' ' => out.push('+'),
            '+' => out.push_str("%2B"),
            _ => out.push(ch),
        }
    }
    out
}

fn styles_for(italic: bool) -> Vec<String> {
    if italic {
        vec!["normal".to_string(), "italic".to_string()]
    } else {
        vec!["normal".to_string()]
    }
}

fn build_http_client() -> Result<reqwest::Client, ServerError> {
    let redirect_policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        if validate_google_font_host(attempt.url().as_str()).is_err() {
            return attempt.error("redirect to disallowed host");
        }
        attempt.follow()
    });

    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(redirect_policy)
        .build()
        .map_err(|err| ServerError::internal(format!("failed to construct HTTP client: {err}")))
}

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, ServerError> {
    if let Some(len) = response.content_length()
        && len > max_bytes as u64
    {
        return Err(ServerError::bad_request(format!(
            "{label} exceeds maximum allowed size of {max_bytes} bytes"
        )));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| ServerError::internal(format!("failed while reading {label}: {err}")))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ServerError::bad_request(format!(
                "{label} exceeds maximum allowed size of {max_bytes} bytes"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn detect_font_extension(url: &Url, bytes: &[u8]) -> &'static str {
    if let Some(ext) = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext.to_ascii_lowercase())
    {
        match ext.as_str() {
            "ttf" => return "ttf",
            "otf" => return "otf",
            "woff2" => return "woff2",
            "woff" => return "woff",
            _ => {}
        }
    }
    if bytes.len() >= 4 {
        match &bytes[..4] {
            b"wOF2" => return "woff2",
            b"wOFF" => return "woff",
            b"OTTO" => return "otf",
            _ => {}
        }
    }
    "ttf"
}

fn is_safe_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.starts_with('.')
}

fn read_manifest(path: &Path) -> Option<FontManifest> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut manifest: FontManifest = serde_json::from_str(&raw).ok()?;
    if manifest.family.trim().is_empty()
        || !is_safe_filename(&manifest.slug)
        || !is_safe_filename(&manifest.css_file)
    {
        return None;
    }
    if manifest.styles.is_empty() {
        manifest.styles = styles_for(manifest.italic);
    } else if manifest.styles.iter().any(|s| s == "italic") {
        manifest.italic = true;
    }
    Some(manifest)
}

fn cache_satisfies(
    cached: &FontManifest,
    dir: &Path,
    requested_weights: &[u16],
    italic: bool,
) -> bool {
    if italic && !cached.italic {
        return false;
    }
    if !requested_weights.iter().all(|w| cached.weights.contains(w)) {
        return false;
    }
    if !dir.join(&cached.css_file).is_file() {
        return false;
    }
    if cached.files.is_empty() {
        return false;
    }
    cached
        .files
        .iter()
        .all(|file| is_safe_filename(file) && dir.join(file).is_file())
}

fn installed_from_manifest(
    manifest: FontManifest,
    dir: &Path,
    workspace_root: Option<&Path>,
    cached: bool,
) -> InstalledFont {
    let css_path_buf = dir.join(&manifest.css_file);
    let css_path = path_to_slash_string(&css_path_buf);
    let css_rel_path = compute_css_rel_path(&css_path_buf, workspace_root);
    let link_tag = format!("<link rel=\"stylesheet\" href=\"{css_rel_path}\">");
    InstalledFont {
        family: manifest.family,
        slug: manifest.slug,
        weights: manifest.weights,
        italic: manifest.italic,
        styles: manifest.styles,
        css_file: manifest.css_file,
        css_path,
        css_rel_path,
        files: manifest.files,
        link_tag,
        cached,
    }
}

fn compute_css_rel_path(css_path: &Path, workspace_root: Option<&Path>) -> String {
    if let Some(root) = workspace_root {
        if let Ok(rel) = css_path.strip_prefix(root) {
            return path_to_slash_string(rel);
        }
        if let Ok(canon_root) = std::fs::canonicalize(root)
            && let Some(parent) = css_path.parent()
            && let Ok(canon_parent) = std::fs::canonicalize(parent)
            && let Some(file_name) = css_path.file_name()
        {
            let canon_css = canon_parent.join(file_name);
            if let Ok(rel) = canon_css.strip_prefix(&canon_root) {
                return path_to_slash_string(rel);
            }
        }
    }
    path_to_slash_string(css_path)
}

fn path_to_slash_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn write_all_css(dir: &Path) -> Result<(), ServerError> {
    let mut css_files: Vec<String> = std::fs::read_dir(dir)
        .map_err(|err| {
            ServerError::internal(format!(
                "failed to read fonts directory {}: {err}",
                dir.display()
            ))
        })?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|path| read_manifest(&path).map(|m| m.css_file))
        .collect();

    css_files.sort();
    css_files.dedup();

    let mut content = String::new();
    for css_file in css_files {
        content.push_str(&format!("@import url(\"./{css_file}\");\n"));
    }
    write_atomic_bytes(&dir.join("all.css"), content.as_bytes())
}

fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> Result<(), ServerError> {
    let parent = path.parent().ok_or_else(|| {
        ServerError::internal(format!("path {} has no parent directory", path.display()))
    })?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("font");
    let tmp_path = parent.join(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    if let Err(err) = std::fs::write(&tmp_path, bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ServerError::internal(format!(
            "failed to write temporary file {}: {err}",
            tmp_path.display()
        )));
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ServerError::internal(format!(
            "failed to rename {} to {}: {err}",
            tmp_path.display(),
            path.display()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("canvas-fonts-test-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn font_slug_validates_and_normalizes() {
        assert_eq!(font_slug("Manrope").unwrap(), "manrope");
        assert_eq!(
            font_slug("  Playfair Display  ").unwrap(),
            "playfair-display"
        );
        assert_eq!(font_slug("M PLUS 1p").unwrap(), "m-plus-1p");
        assert_eq!(font_slug("Noto_Sans--Mono+2").unwrap(), "noto-sans-mono-2");

        assert!(font_slug("").is_err());
        assert!(font_slug("   ").is_err());
        assert!(font_slug("---").is_err());
        assert!(font_slug("../etc/passwd").is_err());
        assert!(font_slug("foo/bar").is_err());
        assert!(font_slug(r"foo\bar").is_err());
        assert!(font_slug("a..b").is_err());
        assert!(font_slug("Шрифт").is_err());
        assert!(font_slug(&"a".repeat(81)).is_err());
        assert_eq!(font_slug(&"A".repeat(80)).unwrap(), "a".repeat(80));
    }

    #[test]
    fn normalize_weights_filters_sorts_dedups_and_defaults() {
        assert_eq!(normalize_weights(&[]), vec![400, 500, 600, 700]);
        assert_eq!(normalize_weights(&[50, 999]), vec![400, 500, 600, 700]);
        assert_eq!(
            normalize_weights(&[700, 400, 700, 99, 901, 100, 900]),
            vec![100, 400, 700, 900]
        );
    }

    #[test]
    fn google_fonts_css_url_formats_normal_and_italic() {
        let normal = google_fonts_css_url("Playfair Display", &[700, 400], false).unwrap();
        assert_eq!(
            normal.as_str(),
            "https://fonts.googleapis.com/css2?family=Playfair+Display:wght@400;700&display=swap"
        );

        let italic = google_fonts_css_url("Playfair Display", &[400, 700], true).unwrap();
        assert_eq!(
            italic.as_str(),
            "https://fonts.googleapis.com/css2?family=Playfair+Display:ital,wght@0,400;0,700;1,400;1,700&display=swap"
        );

        let plus = google_fonts_css_url("M+ 1p", &[], false).unwrap();
        assert_eq!(
            plus.as_str(),
            "https://fonts.googleapis.com/css2?family=M%2B+1p:wght@400;500;600;700&display=swap"
        );

        assert!(google_fonts_css_url("../bad", &[400], false).is_err());
    }

    #[test]
    fn extract_and_rewrite_css_urls_handles_all_quote_styles() {
        let css = r#"
@font-face {
  font-family: 'Manrope';
  src: url(https://fonts.gstatic.com/s/manrope/v23/a.ttf) format('truetype');
}
@font-face {
  font-family: 'Manrope';
  src: URL( 'https://fonts.gstatic.com/s/manrope/v23/b.ttf' ) format('truetype');
}
@font-face {
  font-family: 'Manrope';
  src: url("https://fonts.gstatic.com/s/manrope/v23/a.ttf") format('truetype'),
       url("https://example.com/untouched.ttf");
}
"#;
        let urls = extract_font_urls(css);
        assert_eq!(
            urls,
            vec![
                "https://fonts.gstatic.com/s/manrope/v23/a.ttf",
                "https://fonts.gstatic.com/s/manrope/v23/b.ttf",
                "https://example.com/untouched.ttf",
            ]
        );

        let mut map = HashMap::new();
        map.insert(
            "https://fonts.gstatic.com/s/manrope/v23/a.ttf".to_string(),
            "manrope-0.ttf".to_string(),
        );
        map.insert(
            "https://fonts.gstatic.com/s/manrope/v23/b.ttf".to_string(),
            "manrope-1.ttf".to_string(),
        );
        let rewritten = rewrite_css_urls(css, &map);
        assert!(rewritten.contains(r#"url("./manrope-0.ttf")"#));
        assert!(rewritten.contains(r#"url("./manrope-1.ttf")"#));
        assert!(rewritten.contains(r#"url("https://example.com/untouched.ttf")"#));
        assert!(!rewritten.contains("fonts.gstatic.com"));
    }

    #[test]
    fn validate_google_font_host_enforces_ssrf_guard() {
        assert!(validate_google_font_host("https://fonts.gstatic.com/s/manrope/a.ttf").is_ok());
        assert!(
            validate_google_font_host("https://fonts.googleapis.com/css2?family=Inter").is_ok()
        );

        assert!(validate_google_font_host("http://fonts.gstatic.com/a.ttf").is_err());
        assert!(validate_google_font_host("https://fonts.gstatic.com.evil.com/a.ttf").is_err());
        assert!(validate_google_font_host("https://127.0.0.1/a.ttf").is_err());
        assert!(validate_google_font_host("https://user:pass@fonts.gstatic.com/a.ttf").is_err());
        assert!(validate_google_font_host("https://fonts.gstatic.com:8443/a.ttf").is_err());
        assert!(validate_google_font_host("file:///etc/passwd").is_err());
    }

    #[test]
    fn list_cached_fonts_sorts_ignores_corrupt_and_computes_rel_paths() {
        let workspace = temp_dir("list");
        let data_dir = workspace.join(".canvas-data");
        let dir = fonts_dir(&data_dir);
        std::fs::create_dir_all(&dir).unwrap();

        let manrope = FontManifest {
            family: "Manrope".to_string(),
            slug: "manrope".to_string(),
            weights: vec![400, 700],
            italic: false,
            styles: vec!["normal".to_string()],
            css_file: "manrope.css".to_string(),
            files: vec!["manrope-0.ttf".to_string()],
        };
        let inter = FontManifest {
            family: "Inter".to_string(),
            slug: "inter".to_string(),
            weights: vec![400],
            italic: true,
            styles: vec!["normal".to_string(), "italic".to_string()],
            css_file: "inter.css".to_string(),
            files: vec!["inter-0.ttf".to_string()],
        };

        std::fs::write(
            dir.join("manrope.json"),
            serde_json::to_vec_pretty(&manrope).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("inter.json"),
            serde_json::to_vec_pretty(&inter).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("corrupt.json"), b"{ not valid json").unwrap();

        let listed = list_cached_fonts(&data_dir, Some(&workspace));
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].family, "Inter");
        assert_eq!(listed[0].css_rel_path, ".canvas-data/fonts/inter.css");
        assert_eq!(
            listed[0].link_tag,
            r#"<link rel="stylesheet" href=".canvas-data/fonts/inter.css">"#
        );
        assert_eq!(listed[1].family, "Manrope");
        assert!(listed[1].cached);

        let no_root = list_cached_fonts(&data_dir, None);
        assert_eq!(no_root[0].css_rel_path, no_root[0].css_path);

        write_all_css(&dir).unwrap();
        let all_css = std::fs::read_to_string(dir.join("all.css")).unwrap();
        assert_eq!(
            all_css,
            "@import url(\"./inter.css\");\n@import url(\"./manrope.css\");\n"
        );

        let _ = std::fs::remove_dir_all(&workspace);
    }

    #[tokio::test]
    async fn install_google_font_uses_cache_without_http_when_satisfied() {
        let workspace = temp_dir("cache-hit");
        let data_dir = workspace.join(".canvas-data");
        let dir = fonts_dir(&data_dir);
        std::fs::create_dir_all(&dir).unwrap();

        let manifest = FontManifest {
            family: "Cached Fake Font".to_string(),
            slug: "cached-fake-font".to_string(),
            weights: vec![400, 500, 600, 700],
            italic: true,
            styles: vec!["normal".to_string(), "italic".to_string()],
            css_file: "cached-fake-font.css".to_string(),
            files: vec!["cached-fake-font-0.ttf".to_string()],
        };
        std::fs::write(
            dir.join("cached-fake-font.json"),
            serde_json::to_vec_pretty(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("cached-fake-font.css"), b"/* cached */").unwrap();
        std::fs::write(dir.join("cached-fake-font-0.ttf"), b"\x00\x01\x00\x00").unwrap();

        // Subset of weights and italic=false must hit cache with zero network requests
        // (this font does not exist on Google Fonts, so any HTTP call would fail).
        let installed = install_google_font(
            &data_dir,
            Some(&workspace),
            "Cached Fake Font",
            &[400, 700],
            false,
        )
        .await
        .unwrap();
        assert!(installed.cached);
        assert_eq!(installed.slug, "cached-fake-font");
        assert_eq!(installed.weights, vec![400, 500, 600, 700]);
        assert!(installed.italic);
        assert_eq!(
            installed.css_rel_path,
            ".canvas-data/fonts/cached-fake-font.css"
        );

        let _ = std::fs::remove_dir_all(&workspace);
    }
}
